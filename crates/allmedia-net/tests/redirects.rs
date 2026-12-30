//! What goes along when a server redirects, seen from the servers' side.

// Test helpers (not only #[test] fns) may panic on setup failures.
#![allow(clippy::unwrap_used)]

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use allmedia_net::{
    HopCookies, HopHeaders, Method, Net, NetConfig, NetError, RetryPolicy, SendOptions, StatusCode,
    Url,
    header::{COOKIE, HeaderMap},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const PAGE: &str = "https://page.example/watch?v=1";

/// A server for one test. `/to/<status>/<link>` redirects to the link, any
/// other path is a file.
struct Server {
    url: Url,
    /// Every request in full.
    asked: Arc<Mutex<Vec<String>>>,
}

impl Server {
    async fn start() -> Self {
        Self::slow(Duration::ZERO).await
    }

    /// Waits before each answer.
    async fn slow(wait: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let asked = Arc::<Mutex<Vec<String>>>::default();
        let requests = asked.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                // Small requests to this machine arrive in one piece.
                let mut buf = vec![0; 16 * 1024];
                let n = socket.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = request.split(' ').nth(1).unwrap().to_owned();
                requests.lock().unwrap().push(request);
                tokio::time::sleep(wait).await;

                let head = match path.strip_prefix("/to/").and_then(|p| p.split_once('/')) {
                    Some((status, to)) => format!("{status} Elsewhere\r\nLocation: {to}"),
                    None => "200 OK".into(),
                };
                let reply =
                    format!("HTTP/1.1 {head}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        Self { url, asked }
    }

    fn file(&self) -> Url {
        self.url.join("/file").unwrap()
    }

    /// A link on this server that redirects to `to`.
    fn redirect(&self, status: u16, to: &str) -> Url {
        Url::parse(&format!("{}to/{status}/{to}", self.url)).unwrap()
    }

    /// The last request, and the value of each header in it.
    fn last(&self) -> Asked {
        self.nth_last(0)
    }

    /// The request before the last `n`.
    fn nth_last(&self, n: usize) -> Asked {
        Asked(
            self.asked
                .lock()
                .unwrap()
                .iter()
                .rev()
                .nth(n)
                .unwrap()
                .clone(),
        )
    }

    fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

struct Asked(String);

impl Asked {
    fn method(&self) -> &str {
        self.0.split(' ').next().unwrap()
    }

    fn header(&self, name: &str) -> Option<&str> {
        let (head, _) = self.0.split_once("\r\n\r\n").unwrap();
        head.lines()
            .filter_map(|line| line.split_once(": "))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    fn body(&self) -> &str {
        self.0.split_once("\r\n\r\n").unwrap().1
    }
}

fn net() -> Net {
    Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    })
    .unwrap()
}

fn with_login(mut url: Url) -> Url {
    url.set_username("someone").unwrap();
    url.set_password(Some("hunter2")).unwrap();
    url
}

#[tokio::test]
async fn another_server_gets_no_referer_cookie_or_login() {
    let (first, second) = (Server::start().await, Server::start().await);
    let net = net();
    for status in [301, 302, 303, 307, 308] {
        let link = with_login(first.redirect(status, second.file().as_str()));
        let request = net
            .get(link)
            .header("Referer", PAGE)
            .header("Cookie", "session=1")
            .header("X-Client", "mine");
        let reply = net.send_builder(request).await.unwrap();
        assert_eq!(reply.url(), &second.file());

        let asked = first.last();
        assert_eq!(asked.header("referer"), Some(PAGE));
        assert_eq!(asked.header("cookie"), Some("session=1"));
        assert!(asked.header("authorization").is_some());

        let asked = second.last();
        for name in ["referer", "cookie", "authorization"] {
            assert_eq!(asked.header(name), None, "{name} after a {status}");
        }
        assert_eq!(asked.header("x-client"), Some("mine"));
        assert_eq!(
            asked.header("user-agent"),
            Some(allmedia_net::DEFAULT_USER_AGENT)
        );
    }
}

#[tokio::test]
async fn the_same_server_gets_everything_again() {
    let server = Server::start().await;
    let net = net();
    let request = net
        .get(with_login(server.redirect(302, "/file")))
        .header("Referer", PAGE)
        .header("Cookie", "session=1");
    net.send_builder(request).await.unwrap();
    assert_eq!(server.count(), 2);
    let asked = server.last();
    assert_eq!(asked.header("referer"), Some(PAGE));
    assert_eq!(asked.header("cookie"), Some("session=1"));
    // Basic, someone:hunter2
    assert_eq!(
        asked.header("authorization"),
        Some("Basic c29tZW9uZTpodW50ZXIy")
    );
}

/// The previous link can hold a key in its query.
#[tokio::test]
async fn no_referer_is_made_up() {
    let (first, second) = (Server::start().await, Server::start().await);
    let net = net();
    for to in ["/file", second.file().as_str()] {
        let link = first.redirect(302, to);
        net.send_builder(net.get(link.clone())).await.unwrap();
        // Also not for a request that goes around `Net::send`.
        net.client().get(link).send().await.unwrap();
    }
    let asked = [first.asked, second.asked].map(|asked| asked.lock().unwrap().clone());
    assert_eq!(asked.concat().len(), 8);
    for request in asked.concat() {
        assert_eq!(Asked(request).header("referer"), None);
    }
}

#[tokio::test]
async fn a_way_back_does_not_bring_the_cookie_back() {
    let (first, second) = (Server::start().await, Server::start().await);
    let back = second.redirect(302, first.file().as_str());
    let net = net();
    let request = net
        .get(first.redirect(302, back.as_str()))
        .header("Referer", PAGE)
        .header("Cookie", "session=1");
    net.send_builder(request).await.unwrap();
    assert_eq!((first.count(), second.count()), (2, 1));
    let asked = first.last();
    assert_eq!(
        (asked.header("cookie"), asked.header("referer")),
        (None, None)
    );
}

#[tokio::test]
async fn headers_named_for_the_origin_stay_there_for_good() {
    let (first, second) = (Server::start().await, Server::start().await);
    let options = SendOptions::new().for_origin(["X-Token", "User-Agent", "X-Mine"]);
    let net = net();
    let request = |link: Url| {
        net.get(link)
            .header("X-Token", "t")
            .header("User-Agent", "Browser/1")
            .header("X-Mine", "1")
            .header("X-Mine", "2")
            .header("X-Any", "a")
            .build()
            .unwrap()
    };
    let has =
        |asked: Asked| ["x-token", "x-mine", "x-any"].map(|name| asked.header(name).is_some());

    // On the way within the first origin everything goes along.
    let link = first.redirect(302, "/file");
    let reply = net.send_with(request(link), &options).await.unwrap();
    assert!(!reply.left_origin());
    assert_eq!(has(first.last()), [true, true, true]);
    assert_eq!(first.last().header("user-agent"), Some("Browser/1"));

    // To the second, and from there back to the first.
    let back = second.redirect(302, first.file().as_str());
    let link = first.redirect(302, back.as_str());
    let reply = net.send_with(request(link), &options).await.unwrap();
    assert_eq!(reply.url(), &first.file());
    assert!(reply.left_origin());
    for asked in [second.last(), first.last()] {
        assert_eq!(
            asked.header("user-agent"),
            Some(allmedia_net::DEFAULT_USER_AGENT)
        );
        assert_eq!(has(asked), [false, false, true]);
    }

    // Nobody said anything about them: they go along, but for what is known.
    let link = first.redirect(302, second.file().as_str());
    net.send(request(link)).await.unwrap();
    assert_eq!(has(second.last()), [false, true, true]);
}

#[tokio::test]
async fn https_only_is_for_the_link_itself_too() {
    let server = Server::start().await;
    let net = Net::new(&NetConfig::default()).unwrap();
    let request = net.get(server.file()).build().unwrap();
    let options = SendOptions::new().https_only();
    let err = net.send_any_with(request, &options).await.unwrap_err();
    assert!(matches!(&err, NetError::NotHttps { url } if *url == server.file()));
    assert_eq!(server.count(), 0);
}

/// The caller may use it (it is in the final link), but nobody asked us to.
#[tokio::test]
async fn a_login_in_the_new_link_is_not_sent() {
    let (first, second) = (Server::start().await, Server::start().await);
    let to = with_login(second.file());
    let net = net();
    let request = net.get(first.redirect(302, to.as_str()));
    let reply = net.send_builder(request).await.unwrap();
    assert_eq!(reply.url(), &to);
    let asked = second.last().0;
    assert!(
        !asked.contains("someone") && !asked.contains("hunter2"),
        "{asked}"
    );
    assert_eq!(second.last().header("authorization"), None);

    // A link without a host is meant relative to this one, login included.
    let to = with_login(second.redirect(302, "/file"));
    let request = net.get(first.redirect(302, to.as_str()));
    let reply = net.send_builder(request).await.unwrap();
    assert_eq!(reply.url(), &with_login(second.file()));
}

#[tokio::test]
async fn a_post_is_turned_into_a_get_or_sent_again_as_it_is() {
    let (first, second) = (Server::start().await, Server::start().await);
    let net = net();
    for (status, method, body) in [
        (301, "GET", ""),
        (302, "GET", ""),
        (303, "GET", ""),
        (307, "POST", "a=1"),
        (308, "POST", "a=1"),
    ] {
        for to in ["/file", second.file().as_str()] {
            let request = net
                .request(Method::POST, first.redirect(status, to))
                .header("Content-Type", "text/form")
                .body("a=1");
            net.send_builder(request).await.unwrap();
            let asked = if to == "/file" { &first } else { &second }.last();
            assert_eq!((asked.method(), asked.body()), (method, body), "{status}");
            assert_eq!(
                asked.header("content-type"),
                (method == "POST").then_some("text/form")
            );
        }
    }
}

#[tokio::test]
async fn a_redirect_to_a_link_that_is_not_http() {
    let server = Server::start().await;
    // Would try again if there were any use.
    let net = Net::new(&NetConfig::default()).unwrap();
    for (to, shown) in [
        (
            "ftp://someone:hunter2@files.example/f?key=s3cr3t",
            "ftp://files.example/f",
        ),
        ("magnet:?xt=urn:btih:1&tr=s3cr3t", "magnet:"),
        ("file:///etc/passwd", "file:/etc/passwd"),
        ("mailto:someone@site.example?body=s3cr3t", "…@site.example"),
        ("market://details?id=s3cr3t", "market://details"),
    ] {
        let before = server.count();
        let link = server.redirect(302, to);
        let err = net.send_builder(net.get(link.clone())).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "network error: the server redirected to a link that can't be fetched ({shown})"
            )
        );
        let debug = format!("{err:?}");
        for secret in ["someone", "hunter2", "s3cr3t"] {
            assert!(!debug.contains(secret), "{debug}");
        }
        assert_eq!(server.count(), before + 1, "not tried again");

        // The caller can go on with the link in full.
        match net.send_builder_any(net.get(link)).await {
            Err(NetError::BadRedirect { to: found }) => assert_eq!(found.as_str(), to),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_redirect_to_nowhere_is_a_reply_like_any_other() {
    let server = Server::start().await;
    let net = net();
    let link = server.redirect(302, "http://[broken/");
    let reply = net.send_builder_any(net.get(link)).await.unwrap();
    assert_eq!(reply.status(), StatusCode::FOUND);
}

#[tokio::test]
async fn redirects_are_counted_across_servers() {
    let (first, second) = (Server::start().await, Server::start().await);
    // Three in all: first, second, first, and then the file.
    let link = second.redirect(302, first.file().as_str());
    let link = first.redirect(302, link.as_str());
    let link = second.redirect(302, link.as_str());
    for (max_redirects, enough) in [(3, true), (2, false), (0, false)] {
        let net = Net::new(&NetConfig {
            max_redirects,
            retry: RetryPolicy::NONE,
            ..NetConfig::default()
        })
        .unwrap();
        let before = first.count() + second.count();
        let result = net.send_builder(net.get(link.clone())).await;
        assert_eq!(result.is_ok(), enough, "{max_redirects} allowed");
        if let Err(err) = result {
            assert!(err.to_string().contains("too many redirects"), "{err}");
        }
        let asked = first.count() + second.count() - before;
        assert_eq!(asked, max_redirects + 1);
    }
}

#[tokio::test]
async fn the_time_for_a_request_is_for_all_of_its_redirects() {
    let server = Server::slow(Duration::from_millis(200)).await;
    let link = server.redirect(302, server.redirect(302, "/file").as_str());
    let net = net();
    // Enough for each of the three requests, but not for two.
    let request = net.get(link).timeout(Duration::from_millis(300));
    let err = net.send_builder(request).await.unwrap_err();
    assert!(err.to_string().contains("timed out"), "{err}");
}

/// Gives each server a cookie that names its port, and the path asked for.
fn cookies() -> HopHeaders {
    HopHeaders::new(|url, _| {
        let cookie = format!("at={}{}", url.port().unwrap(), url.path());
        HeaderMap::from_iter([(COOKIE, cookie.parse().unwrap())])
    })
}

#[tokio::test]
async fn each_link_gets_the_headers_made_for_it() {
    let (first, second) = (Server::start().await, Server::start().await);
    let net = net();
    let back = second.redirect(302, first.file().as_str());
    let options = SendOptions::new().each_hop(&cookies());
    for own in [None, Some("own=1")] {
        let link = with_login(first.redirect(302, back.as_str()));
        let mut request = net.get(link.clone()).header("X-Client", "mine");
        if let Some(own) = own {
            request = request.header("Cookie", own);
        }
        let reply = net.send_with(request.build().unwrap(), &options).await;
        assert_eq!(reply.unwrap().url(), &first.file());

        let at = |url: &Url| Some(format!("at={}{}", url.port().unwrap(), url.path()));
        for (asked, url) in [
            (first.nth_last(1), &link),
            (second.last(), &back),
            (first.last(), &first.file()),
        ] {
            // One header, made for this link.
            assert_eq!(asked.header("cookie"), at(url).as_deref());
            assert_eq!(asked.0.matches("at=").count(), 1);
            assert!(!asked.0.contains("own=1"));
            assert_eq!(asked.header("x-client"), Some("mine"));
        }
    }
}

#[tokio::test]
async fn a_repeated_request_gets_them_again() {
    let server = Server::start().await;
    let net = Net::new(&NetConfig {
        retry: RetryPolicy {
            max_attempts: 2,
            base_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    })
    .unwrap();
    let options = SendOptions::new().each_hop(&cookies());
    let link = server.redirect(503, "nowhere");
    let request = net.get(link).build().unwrap();
    let again = request.try_clone().unwrap();
    assert!(net.send_with(request, &options).await.is_err());
    assert_eq!(server.count(), 2);
    for asked in [server.nth_last(1), server.last()] {
        assert_eq!(asked.0.matches("at=").count(), 1);
    }
    // Unless it is to be sent once.
    assert!(net.send_with(again, &options.once()).await.is_err());
    assert_eq!(server.count(), 3);
}

#[tokio::test]
async fn nothing_to_add_leaves_the_request_as_it_is() {
    let server = Server::start().await;
    let net = net();
    let nothing = HopHeaders::new(|_, _| HeaderMap::new());
    for options in [
        SendOptions::new(),
        SendOptions::new().each_hop(&HopHeaders::default()),
        SendOptions::new().each_hop(&nothing),
    ] {
        let link = with_login(server.redirect(302, "/file"));
        let request = net.get(link).header("Cookie", "own=1").header("A", "b");
        let reply = net.send_with(request.build().unwrap(), &options).await;
        reply.unwrap();
    }
    let asked = server.asked.lock().unwrap();
    assert_eq!(asked.len(), 6);
    assert_eq!(asked[..2], asked[2..4]);
    assert_eq!(asked[..2], asked[4..]);
}

/// A server that gives its file only to who brings the cookie, and sends
/// everybody else round in a circle.
#[tokio::test]
async fn a_cookie_set_on_a_redirect_goes_to_the_next_link() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = Url::parse(&format!("http://{}/f", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0; 16 * 1024];
            let n = socket.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            let head = match request.contains("\r\ncookie: seen=1\r\n") {
                true => "200 OK",
                false => "302 Found\r\nLocation: /f\r\nSet-Cookie: seen=1",
            };
            let reply =
                format!("HTTP/1.1 {head}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let net = net();
    let ask = |options: SendOptions| {
        let request = net.get(link.clone()).build().unwrap();
        let net = &net;
        async move { net.send_with(request, &options).await.unwrap().status() }
    };
    assert_eq!(ask(SendOptions::new()).await, StatusCode::OK);

    // Kept, it is there from the start.
    let kept = HopCookies::default();
    let options = SendOptions::new().keep_cookies(&kept);
    assert_eq!(ask(options.clone()).await, StatusCode::OK);
    assert_eq!(format!("{kept:?}"), "HopCookies(1)");
    assert_eq!(ask(options).await, StatusCode::OK);
}

#[tokio::test]
async fn who_reconnects_by_themselves_hear_of_a_failure_at_once() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = Url::parse(&format!("http://{}/f", listener.local_addr().unwrap())).unwrap();
    let asked = Arc::<Mutex<usize>>::default();
    let count = asked.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0; 16 * 1024];
            let _ = socket.read(&mut buf).await;
            let n = {
                let mut count = count.lock().unwrap();
                *count += 1;
                *count
            };
            // Hangs up on the first one, and is busy for the second.
            let status = match n {
                1 => continue,
                2 => "503 Busy",
                _ => "200 OK",
            };
            let reply =
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    let net = Net::new(&NetConfig {
        retry: RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        ..NetConfig::default()
    })
    .unwrap();
    let options = SendOptions::new().no_reconnect();
    let ask = || net.send_with(net.get(link.clone()).build().unwrap(), &options);
    assert!(matches!(ask().await, Err(NetError::Transport(_))));
    assert_eq!(*asked.lock().unwrap(), 1);
    assert!(ask().await.is_ok());
    assert_eq!(*asked.lock().unwrap(), 3);
}
