//! `Net::send_once`: one request, and only to an address the caller allows.

// Test helpers (not only #[test] fns) may panic on setup failures.
#![allow(clippy::unwrap_used)]

use std::{
    net::IpAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use allmedia_net::{Net, NetConfig, NetError, StatusCode, Url, header};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

/// Answers every request with `reply` and keeps the connection open.
async fn server(reply: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::<Mutex<Vec<String>>>::default();
    let requests = asked.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let requests = requests.clone();
            tokio::spawn(async move {
                // Small requests to this machine arrive in one piece.
                let mut buf = vec![0; 16 * 1024];
                while let Ok(n @ 1..) = socket.read(&mut buf).await {
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    requests.lock().unwrap().push(request);
                    let _ = socket.write_all(reply.as_bytes()).await;
                }
            });
        }
    });
    (port, asked)
}

const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";

fn net() -> Net {
    Net::new(&NetConfig::default()).unwrap()
}

async fn once(net: &Net, link: &str, allowed: fn(IpAddr) -> bool) -> Result<StatusCode, NetError> {
    let request = net.get(Url::parse(link).unwrap()).build().unwrap();
    net.send_once(request, allowed).await.map(|r| r.status())
}

fn not_this_machine(address: IpAddr) -> bool {
    !address.is_loopback()
}

fn any(_: IpAddr) -> bool {
    true
}

#[tokio::test]
async fn nothing_is_sent_to_an_address_that_is_not_allowed() {
    let (port, asked) = server(OK).await;
    let net = net();
    for host in ["127.0.0.1", "2130706433", "localhost", "[::1]"] {
        let link = format!("http://{host}:{port}/a?key=hunter2");
        let refused = once(&net, &link, not_this_machine).await.unwrap_err();
        assert!(
            matches!(refused, NetError::AddressNotAllowed { .. }),
            "{refused:?}"
        );
        let text = format!("{refused} {refused:?}");
        assert!(!text.contains("hunter2"), "{text}");
    }
    assert_eq!(asked.lock().unwrap().len(), 0);

    for host in ["127.0.0.1", "localhost"] {
        let status = once(&net, &format!("http://{host}:{port}/a"), any).await;
        assert_eq!(status.unwrap(), StatusCode::OK);
    }
}

#[tokio::test]
async fn a_name_that_changes_its_address_after_the_check_is_refused() {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    // As if the first look-up had given another address than the second.
    fn once_only(_: IpAddr) -> bool {
        ASKED.fetch_add(1, Ordering::SeqCst) == 0
    }
    let (port, asked) = server(OK).await;
    let link = format!("http://localhost:{port}/a");
    let refused = once(&net(), &link, once_only).await.unwrap_err();
    assert!(
        matches!(refused, NetError::AddressNotAllowed { .. }),
        "{refused:?}"
    );
    assert!(ASKED.load(Ordering::SeqCst) > 1);
    assert_eq!(asked.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn an_open_connection_is_no_way_around_the_rule() {
    let (port, asked) = server(OK).await;
    let net = net();
    let link = format!("http://localhost:{port}/a");
    let reply = net.send_builder(net.get(Url::parse(&link).unwrap())).await;
    reply.unwrap().bytes().await.unwrap();
    assert!(once(&net, &link, not_this_machine).await.is_err());
    assert_eq!(asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_redirect_is_handed_back() {
    let (port, asked) = server(
        "HTTP/1.1 302 Found\r\nLocation: ftp://files.example/b\r\nContent-Length: 0\r\n\r\n",
    )
    .await;
    let net = net();
    let link = Url::parse(&format!("http://127.0.0.1:{port}/a#part")).unwrap();
    let reply = net.send_once(net.get(link).build().unwrap(), any).await;
    let reply = reply.unwrap();
    assert_eq!(reply.status(), StatusCode::FOUND);
    assert_eq!(reply.redirect().unwrap().as_str(), "ftp://files.example/b");
    assert_eq!(reply.url().as_str(), format!("http://127.0.0.1:{port}/a"));
    assert_eq!(asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_failure_is_not_asked_again() {
    let (port, asked) =
        server("HTTP/1.1 503 Busy\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n").await;
    let net = net();
    let status = once(&net, &format!("http://127.0.0.1:{port}/a"), any).await;
    assert_eq!(status.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_login_in_a_link_goes_along_as_with_other_requests() {
    let (port, asked) = server(OK).await;
    let link = format!("http://me:pass@127.0.0.1:{port}/a");
    once(&net(), &link, any).await.unwrap();
    let asked = asked.lock().unwrap();
    let header = format!("{}: Basic bWU6cGFzcw==", header::AUTHORIZATION);
    assert!(asked[0].contains(&header), "{}", asked[0]);
}
