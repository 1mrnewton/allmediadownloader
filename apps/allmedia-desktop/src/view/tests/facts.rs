//! What the window shows of the machine around the downloads: a network that
//! is gone, a disk that is full, a file that somebody else has changed. The
//! core and its servers are real, the disks are made up.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    sync::atomic::{AtomicU32, Ordering},
};

use allmedia_core::{DiskFull, DiskProblem};

use super::{super::commands::Command, *};
use crate::theme::{COL_ACTIONS_W, COL_RATE_W, ROW_HINT_MAX_CHARS, SP_4, SP_16, WINDOW_MIN};

/// Where something with this name is on the screen.
fn at(screen: &mut Screen, name: String) -> Bounds<Pixels> {
    screen.place(Box::leak(name.into_boxed_str()))
}

impl Screen<'_> {
    /// A download that has stopped, about which there is this to say.
    fn show_stopped(
        &mut self,
        name: &str,
        state: JobState,
        learn: impl FnOnce(&mut JobDetails),
    ) -> JobId {
        let id = self.show(name, JobState::Paused);
        let mut job = self.read(|view| view.list.get(id).unwrap().job.clone());
        job.state = state;
        learn(&mut job.details);
        self.change(CoreEvent::Changed(job));
        id
    }

    fn change_job(&mut self, id: JobId, change: impl FnOnce(&mut JobView)) {
        let mut job = self.read(|view| view.list.get(id).unwrap().job.clone());
        change(&mut job);
        self.change(CoreEvent::Changed(job));
    }

    fn set_look(&mut self, look: ThemeChoice) {
        self.cx.update(|window, cx| {
            cx.set_global(look.theme(window.appearance()));
            window.refresh();
        });
        self.cx.run_until_parked();
    }
}

fn with_failure(kind: FailureKind) -> impl FnOnce(&mut JobDetails) {
    move |details| details.failure = Some(kind)
}

#[gpui::test]
fn what_a_download_waits_for_is_in_its_row(cx: &mut TestAppContext) {
    let mut screen = open("needs", cx);
    let offline = screen.show_stopped("offline.zip", failed(), |details| {
        details.failure = Some(FailureKind::Network);
        details.waits_for_network = true;
    });
    let full = screen.show_stopped("full.zip", failed(), |details| {
        details.failure = Some(FailureKind::Disk);
        let room = Some(DiskFull {
            needed: 1 << 50,
            free: 0,
        });
        details.facts.disk = Some(DiskProblem::Full { room });
    });
    let joins = screen.show_stopped(
        "joins.zip",
        failed(),
        with_failure(FailureKind::NeedsFfmpeg),
    );
    let later = screen.show_stopped("later.zip", JobState::Queued, |details| {
        details.scheduled = true;
        details.starts_at = Some(history::now() + 60_000);
    });
    let counts = screen.read(|view| view.list.counts());
    assert_eq!((counts.attention, counts.failed, counts.paused), (3, 0, 1));
    let words = [offline, full, joins, later].map(|id| screen.state(id).unwrap());
    assert_eq!(
        words,
        ["No network", "Disk full", "Needs ffmpeg", "Scheduled"]
    );

    for look in [ThemeChoice::Dark, ThemeChoice::Light] {
        screen.set_look(look);
        for (id, name, button) in [
            (offline, "offline.zip", "retry"),
            (full, "full.zip", "retry"),
            (joins, "joins.zip", "settings"),
        ] {
            let hint = screen.read(|view| {
                let row = view.list.get(id).unwrap();
                row.hint(&view.surroundings()).unwrap()
            });
            assert!(hint.chars().count() <= ROW_HINT_MAX_CHARS, "{hint}");
            let hint = at(&mut screen, format!("hint {hint}"));
            let row = at(&mut screen, format!("row {name}"));
            assert!(row.contains(&hint.origin) && hint.size.width > px(0.));
            // The button ends where the row does, over what is Speed in the
            // others, and More stands before it.
            let button = at(&mut screen, format!("{button} {name}"));
            assert_eq!(button.right(), row.right() - px(SP_16));
            let place = COL_RATE_W + SP_16 + COL_ACTIONS_W;
            assert!(button.left() > button.right() - px(place));
            screen.point_at(Box::leak(format!("row {name}").into_boxed_str()));
            let more = at(&mut screen, format!("more {name}"));
            assert_eq!(more.right(), button.left() - px(SP_4));
        }
    }
    for (filter, held) in [
        (Filter::NeedsAttention, vec![joins, full, offline]),
        (Filter::Paused, vec![later]),
    ] {
        let shown = screen.view.update(screen.cx, |view, cx| {
            view.set_filter(filter, cx);
            view.order()
        });
        assert_eq!(shown, held);
        screen.cx.run_until_parked();
    }
}

#[gpui::test]
fn in_a_narrow_window_the_button_keeps_its_place(cx: &mut TestAppContext) {
    let mut screen = open("needs-narrow", cx);
    screen
        .cx
        .simulate_resize(size(px(WINDOW_MIN.0), px(WINDOW_MIN.1)));
    screen.show_stopped(
        "joins.zip",
        failed(),
        with_failure(FailureKind::NeedsFfmpeg),
    );
    let row = screen.place("row joins.zip");
    let button = screen.place("settings joins.zip");
    assert_eq!(button.right(), row.right() - px(SP_16));
    assert!(button.left() >= button.right() - px(COL_RATE_W));
    // More is over the end of the bar.
    screen.point_at("row joins.zip");
    let more = screen.place("more joins.zip");
    assert_eq!(more.right(), button.left() - px(SP_4));
    screen.click("more joins.zip");
    assert!(screen.has_menu());
}

#[gpui::test]
fn the_menu_of_what_waits_has_what_helps(cx: &mut TestAppContext) {
    let mut screen = open("needs-menu", cx);
    let later = screen.show_stopped("later.zip", JobState::Queued, |details| {
        details.scheduled = true;
    });
    let joins = screen.show_stopped(
        "joins.zip",
        failed(),
        with_failure(FailureKind::NeedsFfmpeg),
    );
    for (id, allowed) in [
        (later, vec![Command::Pause, Command::StartNow]),
        (joins, vec![Command::Retry, Command::CopyDetails]),
    ] {
        for command in [
            Command::Pause,
            Command::StartNow,
            Command::Retry,
            Command::CopyDetails,
        ] {
            let is_allowed = screen.read(|view| view.list.allows(command, &[id]));
            assert_eq!(is_allowed, allowed.contains(&command), "{command:?}");
        }
    }
    // The details have the whole sentence.
    let said = screen.read(|view| {
        let row = view.list.get(joins).unwrap();
        row.failure_message(&view.surroundings()).unwrap()
    });
    assert!(said.contains("marked “Video + sound”"), "{said}");
    // It has come: nothing is to be set up any more.
    let has_come = |view: &mut MainView, window: &mut Window, cx: &mut Context<MainView>| {
        view.ffmpeg_was_looked_for(true, window, cx);
    };
    let view = screen.view.clone();
    screen.cx.update(|window, cx| {
        view.update(cx, |view, cx| has_come(view, window, cx));
    });
    screen.cx.run_until_parked();
    screen.place("hint ffmpeg is there now");
    screen.place("retry joins.zip");
}

// ---- the network -------------------------------------------------------------

/// A server that is not running: its port refuses connections.
struct Dead(SocketAddr);

impl Dead {
    /// The port is one that no system hands out by itself: it is to stay free
    /// until the server runs again.
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let next = std::process::id() * 40 + NEXT.fetch_add(1, Ordering::SeqCst);
            let port = 10_000 + u16::try_from(next % 10_000).unwrap();
            let address = SocketAddr::from(([127, 0, 0, 1], port));
            if TcpListener::bind(address).is_ok() {
                return Self(address);
            }
        }
    }

    fn link(&self, name: &str) -> String {
        format!("http://{}/{name}", self.0)
    }

    /// It runs again, and has the same small file behind every link.
    fn revive(&self) {
        let listener = TcpListener::bind(self.0).unwrap();
        thread::spawn(move || {
            for socket in listener.incoming() {
                let Ok(mut socket) = socket else { return };
                let (mut head, mut byte) = (Vec::new(), [0]);
                while !head.ends_with(b"\r\n\r\n") && matches!(socket.read(&mut byte), Ok(1)) {
                    head.push(byte[0]);
                }
                let mut answer = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n".to_vec();
                if !head.starts_with(b"HEAD ") {
                    answer.extend(b"files");
                }
                let _ = socket.write_all(&answer);
            }
        });
    }
}

#[gpui::test]
fn downloads_go_on_by_themselves_when_the_network_is_back(cx: &mut TestAppContext) {
    let ground = Ground::new("network-back");
    let mut config = CoreConfig::new(&ground.folders.0.downloads);
    config.watch.network_first_pause = Duration::from_millis(20);
    config.watch.network_longest_pause = Duration::from_millis(100);
    let mut screen = open_on(ground, config, cx);
    let servers = [(); 4].map(|()| Dead::new());
    let core = screen.read(|view| view.core.clone());
    let add = |server: &Dead, name: &str, paused| {
        let request = AddRequest {
            paused,
            ..AddRequest::new(server.link(name))
        };
        wait_for(core.add(request), PATIENCE).unwrap().unwrap()
    };
    let [a, b, c, d] = &servers;
    let paused = add(d, "d.bin", true);
    let waiting = [
        add(a, "a.bin", false),
        add(b, "b.bin", false),
        add(c, "c.bin", false),
    ];
    for id in waiting {
        screen.until_state(id, "No network");
    }
    screen.until("the news", |view| view.conditions.no_network);
    let counts = screen.read(|view| view.list.counts());
    assert_eq!((counts.attention, counts.failed, counts.paused), (3, 0, 1));
    // The log says what they do, and not that they failed.
    let lines = screen.read(|view| {
        let row = view.list.get(waiting[0]).unwrap();
        let log = row
            .history
            .log()
            .map(|line| (line.text.to_string(), line.is_error));
        log.collect::<Vec<_>>()
    });
    assert_eq!(
        lines.last().unwrap(),
        &("Waiting for the network.".to_owned(), false)
    );

    for server in &servers {
        server.revive();
    }
    for id in waiting {
        screen.until_state(id, "Done");
    }
    screen.until("the news", |view| !view.conditions.no_network);
    assert_eq!(screen.state(paused), Some("Paused"));
}
