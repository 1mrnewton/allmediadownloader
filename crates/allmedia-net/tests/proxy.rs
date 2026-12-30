//! What users and callers are told when a proxy fails, against small proxies
//! on this machine.

// Test helpers (not only #[test] fns) may panic on setup failures.
#![allow(clippy::unwrap_used)]

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_net::{Method, Net, NetConfig, NetError, ProxyFailure, RetryPolicy, StatusCode, Url};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// The links every failure is tried with: for the first the proxy is sent the
/// request itself, for the second it is asked for a connection.
const LINKS: [&str; 2] = [
    "http://files.example/f.iso?sig=s3cr3t",
    "https://files.example/f.iso?sig=s3cr3t",
];

const WANTS_LOGIN: &[u8] =
    b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n";

/// The header with the login of [`through`], in lower case.
const LOGIN: &str = "\r\nproxy-authorization: basic c29tzw9uztpodw50zxiy\r\n";

/// The heads of the requests a proxy got.
type Heads = Arc<Mutex<Vec<String>>>;

/// A proxy that gives the same answer to every request, then hangs up.
async fn proxy_saying(answer: &'static [u8]) -> (SocketAddr, Heads) {
    proxy_with_site(answer, None).await
}

/// A proxy that gives `answer`, and lets `site` answer to what comes next.
async fn proxy_with_site(
    answer: &'static [u8],
    site: Option<&'static [u8]>,
) -> (SocketAddr, Heads) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let heads = Heads::default();
    let seen = heads.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let head = read_message(&mut socket).await;
            seen.lock().unwrap().push(head);
            let _ = socket.write_all(answer).await;
            if let Some(site) = site {
                read_message(&mut socket).await;
                let _ = socket.write_all(site).await;
            }
            let _ = socket.shutdown().await;
        }
    });
    (addr, heads)
}

/// The head of an HTTP request, or the first message of a TLS handshake.
async fn read_message(socket: &mut TcpStream) -> String {
    const TLS_HANDSHAKE: u8 = 0x16;
    let mut message = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let n = socket.read(&mut chunk).await.unwrap_or(0);
        message.extend_from_slice(&chunk[..n]);
        if n == 0 || message[0] == TLS_HANDSHAKE || message.ends_with(b"\r\n\r\n") {
            return String::from_utf8_lossy(&message).into_owned();
        }
    }
}

/// Goes through the proxy at `address`, with a login, and tries once.
fn through(address: &str) -> NetConfig {
    let mut proxy = Url::parse(address).unwrap();
    proxy.set_username("someone").unwrap();
    proxy.set_password(Some("hunter2")).unwrap();
    NetConfig {
        proxy: Some(proxy),
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    }
}

async fn failure(config: &NetConfig, link: &str) -> NetError {
    let net = Net::new(config).unwrap();
    net.send_builder(net.get(Url::parse(link).unwrap()))
        .await
        .unwrap_err()
}

/// Checks a failure that is the proxy's: how callers see it, and its message,
/// which names the proxy and neither the site nor a login.
fn assert_proxy_failed(err: &NetError, failure: ProxyFailure, message: &str) {
    assert_eq!(err.proxy_failure(), Some(failure), "{err:?}");
    assert_eq!(err.status(), None, "the site did not answer");
    assert!(!err.is_link_expired());
    assert_eq!(err.to_string(), message);
    for text in [err.to_string(), format!("{err:?}")] {
        for hidden in ["files.example", "s3cr3t", "someone", "hunter2"] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
    }
}

#[tokio::test]
async fn a_proxy_that_refuses_the_connection() {
    for link in LINKS {
        // Port 1 is reserved and unused.
        let err = failure(&through("http://127.0.0.1:1"), link).await;
        assert_proxy_failed(
            &err,
            ProxyFailure::Unreachable,
            "network error: the proxy 127.0.0.1:1 could not be reached: connection refused",
        );
        let proxy = err.unreached().unwrap();
        assert_eq!(
            (proxy.host_str(), proxy.port()),
            (Some("127.0.0.1"), Some(1))
        );
        assert!(err.is_refused_connection());
    }
}

#[tokio::test]
async fn a_proxy_that_does_not_exist() {
    for link in LINKS {
        assert_proxy_failed(
            &failure(&through("http://no-such-proxy.invalid"), link).await,
            ProxyFailure::Unreachable,
            "network error: the proxy no-such-proxy.invalid could not be reached: host not found",
        );
    }
}

/// An `https://` proxy that speaks no TLS, or hangs up on it.
#[tokio::test]
async fn a_proxy_without_a_secure_connection() {
    for answer in [&b"HTTP/1.1 400 Bad Request\r\n\r\n"[..], b""] {
        for link in LINKS {
            let (addr, _) = proxy_saying(answer).await;
            let err = failure(&through(&format!("https://{addr}")), link).await;
            let text = err.to_string();
            let start = format!(
                "network error: the proxy {addr} could not be reached: \
                 the secure connection (TLS) failed: "
            );
            assert!(text.starts_with(&start), "{text}");
            assert!(!text.contains("server"), "{text}");
            assert_proxy_failed(&err, ProxyFailure::Unreachable, &text);
            assert_eq!(err.unreached(), None, "somebody was there");
        }
    }
}

#[tokio::test]
async fn a_proxy_that_resets_the_secure_connection_was_reached() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_message(&mut socket).await;
            socket.set_zero_linger().unwrap();
        }
    });
    for link in LINKS {
        let err = failure(&through(&format!("https://{addr}")), link).await;
        assert_eq!(err.proxy_failure(), Some(ProxyFailure::Unreachable));
        assert_eq!(err.unreached(), None, "somebody was there: {err:?}");
        assert!(err.to_string().contains("TLS"), "{err}");

        let err = failure(&through(&format!("http://{addr}")), link).await;
        assert!(!err.to_string().contains("TLS"), "not to this one: {err}");
    }
}

#[tokio::test]
async fn a_proxy_that_wants_a_login() {
    for link in LINKS {
        let (addr, heads) = proxy_saying(WANTS_LOGIN).await;
        // Tried once, although this client would try again.
        let config = NetConfig {
            retry: RetryPolicy::default(),
            ..through(&format!("http://{addr}"))
        };
        assert_proxy_failed(
            &failure(&config, link).await,
            ProxyFailure::LoginRequired,
            &format!("network error: the proxy {addr} wants a valid user name and password"),
        );
        assert_eq!(heads.lock().unwrap().len(), 1, "asked once");
    }
}

/// The proxy answered, not the site: that is no reply to hand over.
#[tokio::test]
async fn send_any_reports_a_proxy_that_wants_a_login() {
    let (addr, _) = proxy_saying(WANTS_LOGIN).await;
    let net = Net::new(&through(&format!("http://{addr}"))).unwrap();
    let request = net.get(Url::parse(LINKS[0]).unwrap());
    let err = net.send_builder_any(request).await.unwrap_err();
    assert_eq!(err.proxy_failure(), Some(ProxyFailure::LoginRequired));
}

#[tokio::test]
async fn a_407_without_a_proxy_is_the_servers_answer() {
    let (addr, _) = proxy_saying(WANTS_LOGIN).await;
    let config = NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    };
    let err = failure(&config, &format!("http://{addr}/f")).await;
    assert_eq!(err.proxy_failure(), None);
    assert_eq!(
        err.status(),
        Some(StatusCode::PROXY_AUTHENTICATION_REQUIRED)
    );
}

#[tokio::test]
async fn a_proxy_that_refuses_the_tunnel() {
    for answer in [
        &b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"[..],
        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n",
        b"not http",
        b"",
    ] {
        let (addr, heads) = proxy_saying(answer).await;
        assert_proxy_failed(
            &failure(&through(&format!("http://{addr}")), LINKS[1]).await,
            ProxyFailure::Refused,
            &format!("network error: the proxy {addr} refused to open the connection"),
        );
        let heads = heads.lock().unwrap();
        assert!(
            heads[0].starts_with("CONNECT files.example:443 "),
            "{heads:?}"
        );
        assert!(heads[0].to_lowercase().contains(LOGIN), "{heads:?}");
    }
}

/// It takes the connection and then says nothing. The site behind it may be
/// just as slow, so the message blames neither.
#[tokio::test]
async fn a_proxy_that_never_opens_the_tunnel() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = NetConfig {
        connect_timeout: Duration::from_millis(100),
        ..through(&format!("http://{addr}"))
    };
    let err = failure(&config, LINKS[1]).await;
    assert_proxy_failed(
        &err,
        ProxyFailure::TimedOut,
        &format!("network error: timed out while connecting through the proxy {addr}"),
    );
    assert_eq!(err.unreached(), None);
}

/// The proxy did its part. What is wrong behind it is the site's.
#[tokio::test]
async fn failures_of_the_site_still_name_the_site() {
    // The connection to the site is open, but there is no TLS behind it.
    for site in [&b"HTTP/1.1 400 Bad Request\r\n\r\n"[..], b""] {
        let (addr, _) = proxy_with_site(b"HTTP/1.1 200 OK\r\n\r\n", Some(site)).await;
        let err = failure(&through(&format!("http://{addr}")), LINKS[1]).await;
        assert_eq!(err.proxy_failure(), None, "{err:?}");
        let text = err.to_string();
        assert!(
            text.starts_with("network error: the secure connection (TLS) failed: "),
            "{text}"
        );
        assert!(
            text.ends_with(" (https://files.example/f.iso)") && !text.contains("proxy"),
            "{text}"
        );
    }

    // The proxy passes on what the site said.
    let (addr, _) =
        proxy_saying(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
    let err = failure(&through(&format!("http://{addr}")), LINKS[0]).await;
    assert_eq!(err.proxy_failure(), None, "{err:?}");
    assert_eq!(
        err.to_string(),
        "server returned 403 Forbidden for http://files.example/f.iso"
    );
}

/// Nothing reached the site, so a POST can be sent again.
#[tokio::test]
async fn a_post_is_repeated_when_the_proxy_did_not_pass_it_on() {
    let (addr, heads) = proxy_saying(b"HTTP/1.1 503 Service Unavailable\r\n\r\n").await;
    let net = Net::new(&NetConfig {
        retry: RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
        },
        ..through(&format!("http://{addr}"))
    })
    .unwrap();
    let request = net.request(Method::POST, Url::parse(LINKS[1]).unwrap());
    let err = net.send_builder(request.body("a=1")).await.unwrap_err();
    assert_eq!(err.proxy_failure(), Some(ProxyFailure::Refused));
    assert_eq!(heads.lock().unwrap().len(), 3);
}

/// The proxy sees every request, so it needs its login each time. The site a
/// redirect leads to needs nothing.
#[tokio::test]
async fn the_proxy_gets_its_login_again_after_a_redirect() {
    let (addr, heads) = proxy_saying(
        b"HTTP/1.1 302 Found\r\nLocation: http://me:pass@cdn.example/f\r\n\
          Content-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    let config = NetConfig {
        max_redirects: 1,
        ..through(&format!("http://{addr}"))
    };
    let err = failure(&config, LINKS[0]).await;
    assert_eq!(err.proxy_failure(), None);
    let heads = heads.lock().unwrap();
    for (head, link) in heads
        .iter()
        .zip(["http://files.example/", "http://cdn.example/"])
    {
        assert!(head.starts_with(&format!("GET {link}")), "{head}");
        assert!(head.to_lowercase().contains(LOGIN), "{head}");
    }
    assert_eq!(heads.len(), 2);
}

/// Sent around `Net`, which knows the proxy. The kind is still there.
#[tokio::test]
async fn errors_of_the_bare_client_tell_the_proxy_too() {
    let net = Net::new(&through("http://127.0.0.1:1")).unwrap();
    let sent = net.client().get(LINKS[1]).send().await;
    let err = NetError::from(sent.unwrap_err());
    assert_eq!(err.proxy_failure(), Some(ProxyFailure::Unreachable));
    assert_eq!(
        err.to_string(),
        "network error: the proxy could not be reached: connection refused \
         (https://files.example/f.iso)"
    );
}

#[test]
fn the_client_does_not_print_the_login() {
    let config = through("http://127.0.0.1:8080");
    for text in [
        format!("{config:?}"),
        format!("{:?}", Net::new(&config).unwrap()),
    ] {
        assert!(text.contains("127.0.0.1:8080"), "{text}");
        assert!(
            !text.contains("someone") && !text.contains("hunter2"),
            "{text}"
        );
    }
}

/// Without a proxy in the settings, those of the environment count. That can't
/// be changed safely in this process, so the test starts itself in another.
#[test]
fn a_proxy_from_the_environment() {
    const INNER: &str = "ALLMEDIA_NET_TEST_INNER";
    if std::env::var_os(INNER).is_none() {
        let mut inner = std::process::Command::new(std::env::current_exe().unwrap());
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "REQUEST_METHOD"] {
            inner.env_remove(name).env_remove(name.to_lowercase());
        }
        let done = inner
            .args(["--exact", "a_proxy_from_the_environment"])
            .env(INNER, "1")
            .env("ALL_PROXY", "http://someone:hunter2@127.0.0.1:1")
            .env("NO_PROXY", "127.0.0.1")
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
        return;
    }

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let config = NetConfig {
            retry: RetryPolicy::NONE,
            ..NetConfig::default()
        };
        for link in LINKS {
            assert_proxy_failed(
                &failure(&config, link).await,
                ProxyFailure::Unreachable,
                "network error: the proxy 127.0.0.1:1 could not be reached: connection refused",
            );
        }
        // Not for the proxy, says `NO_PROXY`.
        let err = failure(&config, "http://127.0.0.1:1/f").await;
        assert_eq!(err.proxy_failure(), None);
        assert_eq!(
            err.to_string(),
            "network error: connection refused (http://127.0.0.1:1/f)"
        );
    });
}
