//! Partners that are broken, hostile or of another build, speaking to the
//! socket by hand.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs::{self, File},
    os::unix::fs::DirBuilderExt,
    sync::mpsc,
    time::Duration,
};

use allmedia_ipc::{
    Browser, Claim, Client, ClientError, Error, Event, Extension, Listener, MAX_CLIENTS, Reply,
    Request, VERSION, claim,
};
use support::{Folder, LIMIT, primary, secondary, send};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::{Instant, advance, pause, timeout},
};

fn frame(json: &str) -> Vec<u8> {
    let length = u32::try_from(json.len()).unwrap().to_le_bytes();
    [&length[..], json.as_bytes()].concat()
}

fn hello(version: u32) -> Vec<u8> {
    frame(&format!(
        r#"{{"protocol":"allmedia-ipc","version":{version},"later":[1]}}"#
    ))
}

async fn read_frame(stream: &mut UnixStream) -> serde_json::Value {
    let length = stream.read_u32_le().await.unwrap();
    let mut body = vec![0; length as usize];
    stream.read_exact(&mut body).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// Connects and writes `bytes`. The other side may have hung up before the
/// last of them.
async fn connect(folder: &Folder, bytes: &[u8]) -> UnixStream {
    let mut stream = UnixStream::connect(folder.socket()).await.unwrap();
    let _ = stream.write_all(bytes).await;
    stream
}

/// Waits until the other side has hung up.
async fn hung_up(stream: &mut UnixStream) {
    let mut rest = Vec::new();
    let _ = timeout(LIMIT, stream.read_to_end(&mut rest))
        .await
        .expect("the connection stays open");
}

/// Stops the clock of the runtime for as long as the answer is kept. It moves
/// only when the test moves it, so nobody runs out of time because the machine
/// is slow.
///
/// By itself the runtime moves a stopped clock to the next deadline when all
/// tasks wait, for a socket too. A blocking task that has not ended keeps it
/// from that. This one ends after [`LIMIT`] at the latest, so a test in which
/// somebody waits for a deadline fails instead of standing still.
fn stop_the_clock() -> mpsc::Sender<()> {
    let (held, let_go) = mpsc::channel();
    tokio::task::spawn_blocking(move || let_go.recv_timeout(LIMIT));
    pause();
    held
}

async fn dropped(listener: &mut Listener) -> ClientError {
    match timeout(LIMIT, listener.next()).await.unwrap() {
        Some(Event::Dropped(error)) => error,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn broken_clients_are_dropped() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let after_hello = |more: &[u8]| [&hello(VERSION), more].concat();
    let cases = [
        (vec![0xff; 4], ClientError::TooLong(u32::MAX)),
        (after_hello(&[0xff; 4]), ClientError::TooLong(u32::MAX)),
        (frame("{\"protocol\":"), ClientError::Protocol),
        (frame("{}"), ClientError::Protocol),
        (b"GET / HTTP/1.1\r\n\r\n".to_vec(), {
            ClientError::TooLong(u32::from_le_bytes(*b"GET "))
        }),
        (
            frame(r#"{"protocol":"other","version":1}"#),
            ClientError::Protocol,
        ),
        (after_hello(&frame("{\"request\":")), ClientError::Protocol),
    ];
    for (bytes, expected) in cases {
        let mut stream = connect(&folder, &bytes).await;
        assert_eq!(dropped(&mut listener).await, expected, "{bytes:?}");
        hung_up(&mut stream).await;
    }
    // Nothing, half a length, half a message: each time nothing follows.
    let mut silent = Vec::new();
    for bytes in [
        vec![],
        vec![1, 0],
        frame("{}")[..5].to_vec(),
        after_hello(&[]),
        after_hello(&[9, 0, 0, 0, b'{']),
    ] {
        silent.push(connect(&folder, &bytes).await);
    }
    for stream in &mut silent {
        assert_eq!(dropped(&mut listener).await, ClientError::TooSlow);
        hung_up(stream).await;
    }
    // Half a message, and gone.
    let mut stream = connect(&folder, &after_hello(&[9, 0, 0, 0, b'{'])).await;
    read_frame(&mut stream).await;
    drop(stream);
    assert_eq!(dropped(&mut listener).await, ClientError::CutOff);
}

#[tokio::test]
async fn others_are_served_beside_broken_clients() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let _clock = stop_the_clock();
    let started = Instant::now();
    let mut broken = Vec::new();
    for bytes in [
        vec![],
        vec![1],
        [&hello(VERSION)[..], &[9, 0, 0, 0]].concat(),
    ] {
        for _ in 0..(MAX_CLIENTS / 4) {
            broken.push(connect(&folder, &bytes).await);
        }
    }
    let client = Client::new(&folder.endpoint());
    let request = Request::add(["https://a.example/f"]);
    let app = async {
        match listener.next().await {
            Some(Event::Request { answer, .. }) => answer.accept(),
            other => panic!("{other:?}"),
        }
    };
    let (accepted, reply) = tokio::join!(app, send(&client, &request));
    assert!(accepted);
    assert_eq!(reply, Reply::Accepted);
    // The request waited for none of the others: they have all their time
    // left.
    assert_eq!(started.elapsed(), Duration::ZERO);
}

#[tokio::test]
async fn more_silent_clients_than_places_hardly_delay_the_others() {
    /// More than the patience with a silent client while all places are
    /// taken, and less than half of the time it has otherwise.
    const STEP: Duration = Duration::from_secs(1);
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let _clock = stop_the_clock();
    let started = Instant::now();
    let mut silent = Vec::new();
    for _ in 1..MAX_CLIENTS {
        silent.push(connect(&folder, &[]).await);
        // The system's queue is short, so the listener must keep up.
        tokio::task::yield_now().await;
    }
    // The last place. That it is greeted shows that the others have theirs.
    let mut last = connect(&folder, &hello(VERSION)).await;
    read_frame(&mut last).await;
    silent.push(last);
    // As many again wait in the queue, and the request behind them.
    for _ in 0..MAX_CLIENTS {
        silent.push(connect(&folder, &[]).await);
    }
    let ask = async {
        let client = secondary(&folder.endpoint()).await;
        send(&client, &Request::Ping).await
    };
    let wait = async {
        advance(STEP).await;
        for _ in 0..MAX_CLIENTS {
            assert_eq!(dropped(&mut listener).await, ClientError::TooSlow);
        }
        // Now those from the queue have the places, one step later.
        advance(STEP).await;
    };
    let (reply, ()) = tokio::join!(ask, wait);
    assert_eq!(reply, Reply::Accepted);
    // It took no more than that: the silent ones were sent away well before
    // the time was up that they have when there is room.
    assert_eq!(started.elapsed(), 2 * STEP);
}

/// All places are taken, but not by silent clients.
#[tokio::test]
async fn clients_that_wait_for_the_app_are_not_sent_away() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let ask = || {
        let client = Client::new(&folder.endpoint());
        tokio::spawn(async move { send(&client, &Request::Show).await })
    };
    let clients: Vec<_> = (0..MAX_CLIENTS).map(|_| ask()).collect();
    let mut answers = Vec::new();
    while answers.len() < MAX_CLIENTS {
        match timeout(LIMIT, listener.next()).await.unwrap() {
            Some(Event::Request { answer, .. }) => answers.push(answer),
            other => panic!("{other:?}"),
        }
    }
    let late = ask();
    tokio::time::sleep(Duration::from_millis(600)).await;
    for answer in answers {
        assert!(answer.accept());
    }
    for client in clients {
        assert_eq!(client.await.unwrap(), Reply::Accepted);
    }
    match timeout(LIMIT, listener.next()).await.unwrap() {
        Some(Event::Request { answer, .. }) => assert!(answer.accept()),
        other => panic!("{other:?}"),
    }
    assert_eq!(late.await.unwrap(), Reply::Accepted);
}

/// All places are taken by clients that wait for the app, and the request of
/// the last one comes at the moment it is sent away.
#[tokio::test]
async fn closing_does_not_wait_for_a_client_that_was_sent_away() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let show = frame(r#"{"request":"show"}"#);
    let mut held = Vec::new();
    for _ in 1..MAX_CLIENTS {
        let stream = connect(&folder, &[&hello(VERSION)[..], &show].concat()).await;
        match timeout(LIMIT, listener.next()).await.unwrap() {
            Some(Event::Request { answer, .. }) => held.push((stream, answer)),
            other => panic!("{other:?}"),
        }
    }
    let connected = Instant::now();
    let mut late = connect(&folder, &hello(VERSION)).await;
    read_frame(&mut late).await;
    // From now on every task has its turn about 100 ms after it is woken. So
    // the listener, whose patience ends after 250 ms, sends the client away
    // before the client gets to see that its request is there.
    let others: Vec<_> = (0..100)
        .map(|_| {
            tokio::spawn(async {
                loop {
                    std::thread::sleep(Duration::from_millis(1));
                    tokio::task::yield_now().await;
                }
            })
        })
        .collect();
    let late = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(320).saturating_sub(connected.elapsed()));
        late.try_write(&show).unwrap();
        late
    });
    // Its request, or that it was dropped.
    let event = timeout(LIMIT, listener.next()).await.unwrap();
    for other in others {
        other.abort();
    }
    // Were the client waited for, closing would take the 30 seconds that the
    // app has for an answer.
    let closed = timeout(LIMIT, listener.close()).await;
    assert!(closed.is_ok(), "still not closed after {event:?}");
    drop((held, late));
}

#[tokio::test]
async fn a_client_that_floods_gets_one_answer_and_is_dropped() {
    let folder = Folder::new();
    let _listener = primary(&folder.endpoint()).await;
    let ping = frame(r#"{"request":"ping"}"#);
    let mut stream = connect(&folder, &[hello(VERSION), ping.clone()].concat()).await;
    let flood = async { while stream.write_all(&ping).await.is_ok() {} };
    timeout(LIMIT, flood).await.expect("the flood goes on");
}

#[tokio::test]
async fn a_client_of_another_version_is_told_ours() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    for theirs in [VERSION - 1, VERSION + 1] {
        let mut stream = connect(&folder, &hello(theirs)).await;
        assert_eq!(read_frame(&mut stream).await["version"], VERSION);
        drop(stream);
        assert_eq!(
            dropped(&mut listener).await,
            ClientError::Version {
                ours: VERSION,
                theirs
            }
        );
    }
}

/// The folder as the app makes it.
fn ipc_folder(folder: &Folder) {
    let path = folder.path().join("ipc");
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

/// The lock of an app that is played by hand.
fn lock(folder: &Folder) -> File {
    ipc_folder(folder);
    let lock = File::create(folder.path().join("ipc").join("lock")).unwrap();
    lock.try_lock().unwrap();
    lock
}

fn note(folder: &Folder, json: &str) {
    fs::write(folder.path().join("ipc").join("app"), json).unwrap();
}

/// Somebody who took the name of the socket: greets as the app would, but
/// does not know the token. Fails if it is sent a request.
fn impostor(folder: &Folder, hello: &'static str) -> tokio::task::JoinHandle<()> {
    let socket = UnixListener::bind(folder.socket()).unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = socket.accept().await.unwrap();
            read_frame(&mut stream).await;
            let _ = stream.write_all(&frame(hello)).await;
            assert_eq!(stream.read(&mut [0; 16]).await.unwrap_or(0), 0);
        }
    })
}

#[tokio::test]
async fn whoever_does_not_know_the_token_gets_no_request() {
    for hello in [
        r#"{"protocol":"allmedia-ipc","version":1}"#,
        r#"{"protocol":"allmedia-ipc","version":1,"token":null}"#,
        r#"{"protocol":"allmedia-ipc","version":1,"token":""}"#,
        r#"{"protocol":"allmedia-ipc","version":1,"token":"guess"}"#,
    ] {
        // Without an app, after a crash of one, and while one is starting.
        let folder = Folder::new();
        ipc_folder(&folder);
        let other = impostor(&folder, hello);
        let client = Client::new(&folder.endpoint());
        let request = Request::add(["https://a.example/f"]);
        let sent = client.send(&request, LIMIT).await;
        assert!(matches!(sent, Err(Error::NotRunning)), "{sent:?}");
        note(&folder, r#"{"token":"0123"}"#);
        let sent = client.send(&request, LIMIT).await;
        assert!(matches!(sent, Err(Error::NotRunning)), "{sent:?}");
        let lock = File::create(folder.path().join("ipc").join("lock")).unwrap();
        lock.try_lock().unwrap();
        let sent = client.send(&request, Duration::from_millis(200)).await;
        assert!(matches!(sent, Err(Error::Unresponsive)), "{sent:?}");
        assert!(!other.is_finished(), "it was sent something");
        other.abort();
    }
}

#[tokio::test]
async fn every_start_has_its_own_token_and_takes_it_along() {
    let folder = Folder::new();
    let path = folder.path().join("ipc").join("app");
    let mut seen = Vec::new();
    for _ in 0..3 {
        let listener = primary(&folder.endpoint()).await;
        let note: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut stream = connect(&folder, &hello(VERSION)).await;
        let token = read_frame(&mut stream).await["token"].clone();
        assert!(token.is_string());
        assert_eq!(token, note["token"]);
        assert!(!seen.contains(&token));
        seen.push(token);
        listener.close().await;
        assert!(!path.exists());
    }
}

#[tokio::test]
async fn an_app_of_another_version_is_a_clear_error() {
    let folder = Folder::new();
    let _lock = lock(&folder);
    note(&folder, r#"{"token":"0123","later":1}"#);
    let other = UnixListener::bind(folder.socket()).unwrap();
    let app = tokio::spawn(async move {
        loop {
            let (mut stream, _) = other.accept().await.unwrap();
            read_frame(&mut stream).await;
            stream.write_all(&hello(VERSION + 1)).await.unwrap();
            // It must not be sent anything it may misunderstand.
            assert_eq!(stream.read(&mut [0; 16]).await.unwrap(), 0);
        }
    });
    let is_version = |e: &Error| matches!(e, Error::Version { ours, theirs } if *ours == VERSION && *theirs == VERSION + 1);
    let claimed = claim(&folder.endpoint()).await;
    assert!(matches!(&claimed, Err(e) if is_version(e)), "{claimed:?}");
    let client = Client::new(&folder.endpoint());
    let sent = client.send(&Request::Ping, LIMIT).await;
    assert!(matches!(&sent, Err(e) if is_version(e)), "{sent:?}");
    assert!(!app.is_finished());
    app.abort();
}

#[tokio::test]
async fn requests_that_make_no_sense_are_refused_with_a_reason() {
    let folder = Folder::new();
    let _listener = primary(&folder.endpoint()).await;
    for (request, reason) in [
        (r#"{"request":"dance"}"#, "unknown"),
        (r#"{"request":"add"}"#, "invalid"),
        (r#"{"request":"add","links":[]}"#, "invalid"),
        (r#"{"request":"add","links":[{"url":"a\nb"}]}"#, "invalid"),
    ] {
        let mut stream = connect(&folder, &[hello(VERSION), frame(request)].concat()).await;
        read_frame(&mut stream).await;
        let reply = read_frame(&mut stream).await;
        assert_eq!(reply["reply"], "refused", "{request}");
        assert_eq!(reply["reason"], reason, "{request}");
    }
}

/// The messages of builds that name nobody, and of ones that this build does
/// not understand.
#[tokio::test]
async fn a_sender_that_is_not_understood_costs_nothing() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let long = format!(
        r#","from":{{"browser":"edge","version":"{}"}}"#,
        "1".repeat(33)
    );
    let edge = Extension::new(Browser::Edge, "1").unwrap();
    for (from, expected) in [
        ("", None),
        (r#","from":"edge""#, None),
        (r#","from":{"browser":"mosaic","version":"1"}"#, None),
        (&long, None),
        (
            r#","from":{"browser":"edge","version":"1","more":[1]}"#,
            Some(edge),
        ),
    ] {
        for request in [r#""ping""#, r#""add","links":[{"url":"a"}]"#] {
            let request = frame(&format!(r#"{{"request":{request}{from}}}"#));
            let mut stream = connect(&folder, &[&hello(VERSION)[..], &request].concat()).await;
            let mut heard = None;
            if request.windows(3).any(|part| part == b"add") {
                loop {
                    match timeout(LIMIT, listener.next()).await.unwrap() {
                        Some(Event::Heard(from)) => heard = Some(from),
                        Some(Event::Request { request, answer }) => {
                            assert_eq!(request, Request::add(["a"]), "{from}");
                            assert!(answer.accept());
                            break;
                        }
                        other => panic!("{other:?}"),
                    }
                }
                assert_eq!(heard, expected, "{from}");
            }
            read_frame(&mut stream).await;
            let reply = read_frame(&mut stream).await;
            assert_eq!(reply, serde_json::json!({"reply": "accepted"}), "{from}");
        }
    }
}

/// Whoever can connect can also say that it is the extension. This keeps out
/// what comes here without meaning to: a second start, another tool.
#[tokio::test]
async fn cookies_are_taken_from_the_extension_only() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let cookies = r#"{"request":"cookies","site":"a.example","cookies":[{"name":"sid","value":"s3cr3t",
        "domain":"a.example","hostOnly":true,"path":"/","secure":true,"httpOnly":true,"session":true}]"#;
    for from in ["", r#","from":"edge""#, r#","from":{"version":"1"}"#] {
        let request = frame(&format!("{cookies}{from}}}"));
        let mut stream = connect(&folder, &[&hello(VERSION)[..], &request].concat()).await;
        read_frame(&mut stream).await;
        let expected = serde_json::json!({
            "reply": "refused",
            "reason": "invalid",
            "message": "cookies are taken from the browser extension only",
        });
        assert_eq!(read_frame(&mut stream).await, expected, "{from}");
    }
    // The first that the app hears of is this one. It need not say its version.
    let request: Request = serde_json::from_str(&format!("{cookies}}}")).unwrap();
    let firefox = Extension::without_version(Browser::Firefox);
    let client = Client::new(&folder.endpoint());
    let app = async {
        let heard = listener.next().await;
        assert!(matches!(&heard, Some(Event::Heard(from)) if *from == firefox));
        let Some(Event::Request {
            request: got,
            answer,
        }) = listener.next().await
        else {
            panic!("no request came");
        };
        assert_eq!(got, request);
        assert!(answer.accept());
    };
    let ((), reply) = tokio::join!(app, client.send_from(Some(&firefox), &request, LIMIT));
    assert_eq!(reply.unwrap(), Reply::Accepted);
}

/// It holds the lock and never listens.
#[tokio::test]
async fn an_app_that_hangs_is_not_replaced() {
    let folder = Folder::new();
    let _lock = lock(&folder);
    let client = Client::new(&folder.endpoint());
    let sent = client
        .send(&Request::Ping, Duration::from_millis(200))
        .await;
    assert!(matches!(sent, Err(Error::Unresponsive)), "{sent:?}");
    let claimed = claim(&folder.endpoint()).await;
    assert!(matches!(claimed, Err(Error::Unresponsive)), "{claimed:?}");
}

/// As when it is just starting: the lock first, then the socket.
#[tokio::test]
async fn a_client_waits_for_an_app_that_is_starting() {
    let folder = Folder::new();
    let lock = lock(&folder);
    let endpoint = folder.endpoint();
    let second = tokio::spawn(async move { claim(&endpoint).await });
    let client = Client::new(&folder.endpoint());
    let sent = tokio::spawn(async move { client.send(&Request::Ping, LIMIT).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!second.is_finished() && !sent.is_finished());
    drop(lock);
    // The one that waited is the app now.
    let Claim::Primary(_listener) = second.await.unwrap().unwrap() else {
        panic!("nobody else is the app");
    };
    // It may have looked just when neither of the two held the lock.
    let sent = sent.await.unwrap();
    assert!(
        matches!(sent, Ok(Reply::Accepted) | Err(Error::NotRunning)),
        "{sent:?}"
    );
}
