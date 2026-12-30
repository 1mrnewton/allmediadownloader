//! Two sides in one process: who is the app, and what is handed over.

mod support;

use std::time::Duration;

use allmedia_ipc::{
    Browser, Client, Error, Event, Extension, Header, LeftOut, Link, LinkKind, MAX_CLIENTS,
    Problem, Reason, Refusal, Reply, Request,
};
use support::{Folder, LIMIT, accept_all, primary, secondary, send};

#[tokio::test]
async fn the_second_one_hands_its_links_to_the_first() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = secondary(&folder.endpoint()).await;

    let mut link = Link::new("https://user:pw@files.example/v.mp4?sig=1");
    link.page_url = Some("https://page.example/watch".into());
    link.page_title = Some("A \"title\"\nwith ünusual text".into());
    link.headers = vec![Header::new("Referer", "https://page.example/")];
    link.file_name = Some("v.mp4".into());
    link.kind = Some(LinkKind::Chosen);
    let request = Request::Add {
        links: vec![link, Link::new("magnet:?xt=urn:btih:a")],
    };

    let app = async {
        let Some(Event::Request { request, answer }) = listener.next().await else {
            panic!("no request came");
        };
        assert!(answer.accept());
        request
    };
    let (received, reply) = tokio::join!(app, send(&client, &request));
    assert_eq!(received, request);
    assert_eq!(reply, Reply::Accepted);
}

#[tokio::test]
async fn the_app_hears_which_extension_sent_a_request() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = secondary(&folder.endpoint()).await;
    let edge = Extension::new(Browser::Edge, "0.1.0").unwrap();
    let firefox = Extension::new(Browser::Firefox, "0.2").unwrap();
    // The app is busy, and a ping is answered all the same.
    for from in [&edge, &firefox] {
        let reply = client.send_from(Some(from), &Request::Ping, LIMIT).await;
        assert_eq!(reply.unwrap(), Reply::Accepted);
    }
    for expected in [&edge, &firefox] {
        match listener.next().await {
            Some(Event::Heard(from)) => assert_eq!(&from, expected),
            other => panic!("{other:?}"),
        }
    }
    let app = async {
        let Some(Event::Heard(from)) = listener.next().await else {
            panic!("nobody is named");
        };
        let Some(Event::Request { request, answer }) = listener.next().await else {
            panic!("no request came");
        };
        assert!(answer.accept());
        (from, request)
    };
    let request = Request::add(["a"]);
    let (received, reply) = tokio::join!(app, client.send_from(Some(&edge), &request, LIMIT));
    assert_eq!(received, (edge, request));
    assert_eq!(reply.unwrap(), Reply::Accepted);
}

#[tokio::test]
async fn an_app_that_takes_no_note_of_pings_does_not_hold_them_up() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = secondary(&folder.endpoint()).await;
    let from = Extension::new(Browser::Chrome, "0.1.0").unwrap();
    for _ in 0..MAX_CLIENTS + 5 {
        let reply = client.send_from(Some(&from), &Request::Ping, LIMIT).await;
        assert_eq!(reply.unwrap(), Reply::Accepted);
    }
    // Those that found no room are gone, and a request still arrives.
    let app = async {
        let mut heard = 0;
        loop {
            match listener.next().await {
                Some(Event::Heard(_)) => heard += 1,
                Some(Event::Request { answer, .. }) => {
                    assert!(answer.accept());
                    return heard;
                }
                other => panic!("{other:?}"),
            }
        }
    };
    let (heard, reply) = tokio::join!(app, send(&client, &Request::Show));
    assert_eq!(heard, MAX_CLIENTS);
    assert_eq!(reply, Reply::Accepted);
}

/// A line break is all it takes to spoil a link.
#[tokio::test]
async fn a_bad_link_is_answered_by_its_place_and_the_others_arrive() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = secondary(&folder.endpoint()).await;
    let bad = "https://bob:hunter2@files.example/s3cr3t\n?token=tok3n";
    let request = Request::add(["https://a.example/1", "https://a.example/2", bad]);
    let app = async {
        let Some(Event::Request { request, answer }) = listener.next().await else {
            panic!("no request came");
        };
        assert_eq!(answer.left_out().len(), 1);
        assert!(answer.accept());
        request
    };
    let (received, reply) = tokio::join!(app, send(&client, &request));
    assert_eq!(
        received,
        Request::add(["https://a.example/1", "https://a.example/2"])
    );
    let third = LeftOut {
        number: 3,
        message: "a link is not valid".into(),
    };
    assert_eq!(reply, Reply::AcceptedWithout(vec![third]));

    // The next request starts afresh.
    let app = async {
        let Some(Event::Request { answer, .. }) = listener.next().await else {
            panic!("no request came");
        };
        assert!(answer.accept());
    };
    let request = Request::add(["a"]);
    let ((), reply) = tokio::join!(app, send(&client, &request));
    assert_eq!(reply, Reply::Accepted);

    // Of only bad ones the app hears nothing.
    let sent = client.send(&Request::add([bad, bad]), LIMIT).await;
    let problem = Problem::Invalid { what: "a link" };
    assert!(
        matches!(&sent, Err(Error::Request(p)) if *p == problem),
        "{sent:?}"
    );
}

/// The app counts what it got, and the client what it sent.
#[tokio::test]
async fn what_the_app_did_not_take_is_answered_by_its_place_too() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = secondary(&folder.endpoint()).await;
    let app = async {
        let Some(Event::Request { request, answer }) = listener.next().await else {
            panic!("no request came");
        };
        assert_eq!(request, Request::add(["b", "d", "e", "g"]));
        assert!(answer.accept_without([(0, "Not b."), (2, "Not e."), (3, "Not g.")]));
    };
    let request = Request::add(["\0", "b", "\0", "d", "e", "\0", "g", "\0"]);
    let ((), reply) = tokio::join!(app, send(&client, &request));
    let Reply::AcceptedWithout(left_out) = reply else {
        panic!("{reply:?}");
    };
    let bad = "a link is not valid";
    assert_eq!(
        left_out
            .iter()
            .map(|link| (link.number, link.message.as_str()))
            .collect::<Vec<_>>(),
        [
            (1, bad),
            (2, "Not b."),
            (3, bad),
            (5, "Not e."),
            (6, bad),
            (7, "Not g."),
            (8, bad),
        ]
    );
}

#[tokio::test]
async fn the_app_can_say_no_and_why() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = secondary(&folder.endpoint()).await;
    let app = async {
        let Some(Event::Request { request, answer }) = listener.next().await else {
            panic!("no request came");
        };
        assert_eq!(request, Request::Show);
        assert!(answer.refuse("there is no window"));
    };
    let ((), reply) = tokio::join!(app, send(&client, &Request::Show));
    assert_eq!(
        reply,
        Reply::Refused(Refusal {
            reason: Reason::Declined,
            message: "there is no window".into(),
        })
    );
}

/// Its own sentence is no part of the request, whatever that holds.
#[tokio::test]
async fn a_sentence_of_the_app_arrives_whole() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = secondary(&folder.endpoint()).await;
    let sentence = "This is no link: links start with http:// or https://";
    for (is_fixed, expected) in [
        (true, sentence),
        (false, "This is no …: links start with http://…"),
    ] {
        let app = async {
            let Some(Event::Request { answer, .. }) = listener.next().await else {
                panic!("no request came");
            };
            assert!(match is_fixed {
                true => answer.refuse_with(sentence),
                false => answer.refuse(sentence),
            });
        };
        let request = Request::add(["link"]);
        let ((), reply) = tokio::join!(app, send(&client, &request));
        let Reply::Refused(refusal) = reply else {
            panic!("it was refused");
        };
        assert_eq!(refusal.reason, Reason::Declined);
        assert_eq!(refusal.message, expected);
    }
}

#[tokio::test]
async fn a_request_the_app_drops_is_refused() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = Client::new(&folder.endpoint());
    let (event, reply) = tokio::join!(
        async { drop(listener.next().await) },
        send(&client, &Request::Show)
    );
    let () = event;
    assert!(
        matches!(&reply, Reply::Refused(r) if r.reason == Reason::Unanswered),
        "{reply:?}"
    );
}

#[tokio::test]
async fn a_ping_is_answered_while_the_app_is_busy() {
    let folder = Folder::new();
    let _listener = primary(&folder.endpoint()).await;
    let client = Client::new(&folder.endpoint());
    assert_eq!(send(&client, &Request::Ping).await, Reply::Accepted);
}

#[tokio::test]
async fn an_app_that_does_not_answer_leaves_the_outcome_open() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let client = Client::new(&folder.endpoint());
    let sent = client
        .send(&Request::Show, Duration::from_millis(300))
        .await;
    assert!(matches!(sent, Err(Error::NoReply)), "{sent:?}");
    let Some(Event::Request { answer, .. }) = listener.next().await else {
        panic!("no request came");
    };
    // The client is gone; the app may hear so now or not at all.
    let _ = answer.accept();
}

#[tokio::test]
async fn without_an_app_nothing_is_sent() {
    let folder = Folder::new();
    let client = Client::new(&folder.endpoint());
    let sent = client.send(&Request::Ping, LIMIT).await;
    assert!(matches!(sent, Err(Error::NotRunning)), "{sent:?}");
    // Asking does not make this process, or its files, look like the app.
    assert!(!folder.path().join("ipc").exists());
}

#[tokio::test]
async fn a_request_over_a_limit_is_not_sent() {
    let folder = Folder::new();
    let client = Client::new(&folder.endpoint());
    let none = client.send(&Request::add([""; 0]), LIMIT).await;
    assert!(
        matches!(none, Err(Error::Request(Problem::NoLinks))),
        "{none:?}"
    );
    // Every link is within its limit, and all of them are over 1 MiB.
    let large = client
        .send(&Request::add(vec!["a".repeat(16 * 1024); 70]), LIMIT)
        .await;
    assert!(
        matches!(large, Err(Error::Request(Problem::TooLarge))),
        "{large:?}"
    );
}

#[tokio::test]
async fn a_request_just_under_the_limit_arrives() {
    let folder = Folder::new();
    let app = accept_all(primary(&folder.endpoint()).await);
    let client = Client::new(&folder.endpoint());
    let large = Request::add(vec!["a".repeat(16 * 1024); 63]);
    assert_eq!(send(&client, &large).await, Reply::Accepted);
    app.abort();
}

#[tokio::test]
async fn many_clients_are_served_at_once() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let clients: Vec<_> = (0..30)
        .map(|n| {
            let client = Client::new(&folder.endpoint());
            tokio::spawn(async move { send(&client, &Request::add([format!("a{n}")])).await })
        })
        .collect();
    // All of them wait for an answer before the first one gets it.
    let mut answers = Vec::new();
    while answers.len() < 30 {
        if let Some(Event::Request { answer, .. }) = listener.next().await {
            answers.push(answer);
        }
    }
    for answer in answers {
        assert!(answer.accept());
    }
    for client in clients {
        assert_eq!(client.await.unwrap(), Reply::Accepted);
    }
}

#[tokio::test]
async fn two_data_folders_are_two_apps() {
    let (a, b) = (Folder::new(), Folder::new());
    let _a = primary(&a.endpoint()).await;
    let _b = primary(&b.endpoint()).await;
}

#[tokio::test]
async fn one_data_folder_has_one_app_however_it_is_written() {
    let folder = Folder::new();
    let _listener = primary(&folder.endpoint()).await;
    let roundabout = folder.path().join("ipc").join("..");
    secondary(&allmedia_ipc::Endpoint::new(&roundabout).unwrap()).await;
}

#[tokio::test]
async fn closing_or_dropping_makes_room_for_the_next() {
    let folder = Folder::new();
    for _ in 0..5 {
        primary(&folder.endpoint()).await.close().await;
        drop(primary(&folder.endpoint()).await);
    }
    let client = Client::new(&folder.endpoint());
    let sent = client.send(&Request::Ping, LIMIT).await;
    assert!(matches!(sent, Err(Error::NotRunning)), "{sent:?}");
}

#[tokio::test]
async fn closing_sends_the_answers_already_given_and_refuses_the_rest() {
    let folder = Folder::new();
    let mut listener = primary(&folder.endpoint()).await;
    let ask = || {
        let client = Client::new(&folder.endpoint());
        tokio::spawn(async move { client.send(&Request::Show, LIMIT).await })
    };
    let first = ask();
    let Some(Event::Request { answer, .. }) = listener.next().await else {
        panic!("no request came");
    };
    let second = ask();
    // Until the second one is in the queue as well.
    tokio::time::sleep(Duration::from_millis(300)).await;
    answer.accept();
    listener.close().await;
    assert_eq!(first.await.unwrap().unwrap(), Reply::Accepted);
    // On a very busy machine it may have come too late even for the queue.
    let second = second.await.unwrap();
    let refused = matches!(&second, Ok(Reply::Refused(r)) if r.reason == Reason::Unanswered);
    assert!(
        refused || matches!(&second, Err(Error::NotRunning)),
        "{second:?}"
    );
}
