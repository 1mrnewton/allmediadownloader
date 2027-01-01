//! What the window shows of the machine around the downloads: a network that
//! is gone, a disk that is full, a file that somebody else has changed. The
//! core and its servers are real, the disks are made up.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

use allmedia_core::{DiskFull, DiskLook, DiskProblem, LookAtDisk};

use super::{
    super::{
        banners::Matter,
        commands::Command,
        needs::tests::{conditions, disk},
    },
    *,
};
use crate::{
    clipboard::Shown,
    theme::{
        COL_ACTIONS_W, COL_RATE_W, ROW_HINT_MAX_CHARS, SP_4, SP_16, WINDOW_MIN, features_name,
    },
};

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

    pub(super) fn set_look(&mut self, look: ThemeChoice) {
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
    screen
        .view
        .update(screen.cx, |view, cx| view.ffmpeg_was_looked_for(true, cx));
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

// ---- the banners --------------------------------------------------------------

/// The matters of the banner in the order of the design, and what each says.
const MATTERS: [&str; 6] = [
    "banner Can’t write to /nowhere.",
    "banner No internet connection. Downloads resume when it’s back.",
    "banner Macintosh HD is almost full. The active downloads need 3.00 GB more.",
    "banner 1 download needs ffmpeg.",
    "banner 1 download is waiting for your choice.",
    "banner Download the link you copied? a.example/…/file.zip",
];

impl Screen<'_> {
    /// Has just these matters last.
    fn last(&mut self, matters: &[usize]) {
        let lasts = |matter: usize| matters.contains(&matter);
        self.view.update(self.cx, |view, cx| {
            view.set_blocked(lasts(0).then_some(Path::new("/nowhere")));
            view.offered = lasts(5).then(|| Offered {
                count: 1,
                first: Shown::Link("a.example/…/file.zip".to_owned()),
            });
            cx.notify();
        });
        const GB: u64 = 1 << 30;
        let missing = if lasts(2) { 3 * GB } else { 0 };
        let now = conditions(lasts(1), [disk("Macintosh HD", GB, missing)]);
        self.change(CoreEvent::Conditions(Arc::new(now)));
        let rows = self.read(|view| view.list.those(&view.order(), |_| true).len());
        assert_eq!(rows, 0);
        if lasts(3) {
            self.show_stopped("joins", failed(), with_failure(FailureKind::NeedsFfmpeg));
        }
        if lasts(4) {
            let asks = self.show_stopped("asks", JobState::Paused, |details| {
                details.awaiting_choice = true;
            });
            self.view.update(self.cx, |view, cx| {
                view.list.leave_to_user(asks, true);
                cx.notify();
            });
        }
        self.cx.run_until_parked();
    }

    fn clear(&mut self) {
        for id in self.read(MainView::order) {
            self.change(CoreEvent::Removed(id));
        }
    }
}

#[gpui::test]
fn one_banner_shows_at_a_time_and_goes_with_its_matter(cx: &mut TestAppContext) {
    let ground = Ground::new("banners");
    let mut config = CoreConfig::new(&ground.folders.0.downloads);
    // The core tells of a change of the disk, which would come between what
    // is made up here. This disk never changes.
    config.watch.disk = LookAtDisk::new(|_: &Path| {
        Ok(DiskLook {
            id: "disk".to_owned(),
            name: Some("Macintosh HD".to_owned()),
            free: 1 << 40,
        })
    });
    let mut screen = open_on(ground, config, cx);
    screen.until("a look", |view| !view.conditions.disks.is_empty());
    let place = |matter: &Matter| match matter {
        Matter::Folder { .. } => 0,
        Matter::NoNetwork => 1,
        Matter::DiskLow { .. } => 2,
        Matter::Ffmpeg { .. } => 3,
        Matter::Waiting(_) => 4,
        Matter::Copied(_) => 5,
    };
    let mut shown = |matters: &[usize]| {
        screen.last(matters);
        let shown = screen.read(|view| view.matter().as_ref().map(place));
        if let Some(shown) = shown {
            // It is drawn, over all of the main column.
            let banner = screen.place(MATTERS[shown]);
            assert_eq!(banner, screen.place("banner"));
            assert_eq!(banner.left(), px(SIDEBAR_W));
        }
        screen.clear();
        shown
    };
    assert_eq!(shown(&[]), None);
    for first in 0..MATTERS.len() {
        for second in first + 1..MATTERS.len() {
            assert_eq!(shown(&[first, second]), Some(first), "with {second}");
            assert_eq!(shown(&[second]), Some(second), "after {first}");
        }
        assert_eq!(shown(&[first]), Some(first));
        assert_eq!(shown(&[]), None);
    }
    assert_eq!(shown(&[0, 1, 2, 3, 4, 5]), Some(0));
}

// ---- the disk -------------------------------------------------------------------

#[gpui::test]
fn the_status_bar_says_how_much_room_there_is(cx: &mut TestAppContext) {
    const GB: u64 = 1 << 30;
    let ground = Ground::new("room");
    let mut config = CoreConfig::new(&ground.folders.0.downloads);
    let free = Arc::new(AtomicU64::new(212 * GB));
    let look = free.clone();
    config.watch.disk = LookAtDisk::new(move |_: &Path| {
        Ok(DiskLook {
            id: "disk".to_owned(),
            name: Some("Macintosh HD".to_owned()),
            free: look.load(Ordering::SeqCst),
        })
    });
    config.watch.disk_every = Duration::from_millis(20);
    // Written from its beginning to its end, the file takes up only what has
    // come. With several gaps in it, the system gives it all of its room
    // after a few seconds, and then it needs no more.
    config.connections = Some(1);
    let mut screen = open_on(ground, config, cx);
    screen.until("a look", |view| !view.conditions.disks.is_empty());
    let bar = screen.place("212 GB free on Macintosh HD");
    let window = screen.cx.update(|window, _| window.viewport_size());
    assert_eq!(bar.right(), window.width - px(SP_16));

    // The download that runs needs more than there is.
    screen.download("/large.bin", 40_000_000, JobState::Downloading);
    free.store(1 << 20, Ordering::SeqCst);
    let is_low = |view: &MainView| matches!(view.matter(), Some(Matter::DiskLow { .. }));
    screen.until("the warning", is_low);
    let warns = screen.place("low: 1.00 MB free on Macintosh HD");
    // With a mark before it.
    let end = screen.place("212 GB free on Macintosh HD").right();
    assert_eq!(warns.right(), end);
    let told = screen.read(|view| view.conditions.disks[0].is_low());
    assert!(told);

    free.store(212 * GB, Ordering::SeqCst);
    screen.until("the end of it", |view| view.matter().is_none());
}

/// Room again starts nothing: the row says that there is some.
#[gpui::test]
fn a_disk_with_room_again_says_so_and_waits_for_the_user(cx: &mut TestAppContext) {
    let ground = Ground::new("room-again");
    let mut config = CoreConfig::new(&ground.folders.0.downloads);
    let free = Arc::new(AtomicU64::new(1 << 20));
    let look = free.clone();
    config.watch.disk = LookAtDisk::new(move |_: &Path| {
        Ok(DiskLook {
            id: "disk".to_owned(),
            name: Some("Macintosh HD".to_owned()),
            free: look.load(Ordering::SeqCst),
        })
    });
    config.watch.disk_every = Duration::from_millis(20);
    let server = ground.server.state.clone();
    // More than any disk has.
    server.announced_len.store(1 << 50, Ordering::SeqCst);
    let link = ground.server.url();
    let mut screen = open_on(ground, config, cx);
    let core = screen.read(|view| view.core.clone());
    let id = wait_for(core.add(AddRequest::new(link)), PATIENCE);
    let id = id.unwrap().unwrap();
    screen.until_state(id, "Disk full");
    let hint = |view: &MainView| {
        let row = view.list.get(id).unwrap();
        row.hint(&view.surroundings()).unwrap()
    };
    // Rounded up, and with what the core leaves free besides.
    screen.until("the disk's name", |view| {
        hint(view) == "Free up 1024.1 TB on Macintosh HD"
    });
    // No banner, no toast: the row says it.
    assert_eq!(screen.read(MainView::matter), None);
    assert_eq!(screen.told(), [""; 0]);

    free.store(1 << 52, Ordering::SeqCst);
    screen.until("room", |view| hint(view) == "There’s enough space again");
    screen.a_while();
    assert_eq!(screen.state(id), Some("Disk full"));
    server.announced_len.store(0, Ordering::SeqCst);
    let row = screen.read(|view| view.list.get(id).unwrap().job.name.clone());
    screen.click(Box::leak(format!("retry {row}").into_boxed_str()));
    screen.until_state(id, "Done");
}

// ---- a file that was left -----------------------------------------------------

#[gpui::test]
fn a_file_that_is_not_the_downloaded_one_is_left_and_told_of(cx: &mut TestAppContext) {
    let mut screen = open("left", cx);
    let ids = ["/a.bin", "/b.bin", "/c.bin", "/d.bin"]
        .map(|path| screen.download(path, 1000, JobState::Completed));
    let [a, b, c, d] = ids;
    let file = |name: &str| screen.folders.0.downloads.join(name);
    let files = ["a.bin", "b.bin", "c.bin", "d.bin"].map(file);
    for file in &files[..3] {
        std::fs::remove_file(file).unwrap();
        std::fs::write(file, "somebody else’s").unwrap();
    }
    let remove = |screen: &mut Screen, ids: &[JobId]| {
        screen
            .view
            .update(screen.cx, |view, cx| view.remove(ids, true, cx));
        screen.until("the rows to go", |view| {
            ids.iter().all(|id| view.list.get(*id).is_none())
        });
    };
    let says = |screen: &mut Screen, text: &str| {
        // The answer comes after the news.
        let end = Instant::now() + PATIENCE;
        while !screen.told().iter().any(|told| told == text) {
            assert!(Instant::now() < end, "{text}: {:?}", screen.told());
            screen.a_while();
        }
    };
    remove(&mut screen, &[a]);
    says(
        &mut screen,
        "“a.bin” was left: it isn’t the file that was downloaded.",
    );
    remove(&mut screen, &[b, c]);
    says(&mut screen, "Removed 2 downloads.");
    says(
        &mut screen,
        "2 files were left: they aren’t the ones that were downloaded.",
    );
    // The file that was downloaded goes, and there is nothing to say.
    remove(&mut screen, &[d]);
    screen.until("the file to go", |_| !files[3].exists());
    screen.a_while();
    assert!(!screen.told().iter().any(|told| told.contains("d.bin")));
    for file in &files[..3] {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "somebody else’s");
    }
}

/// A tooltip is set like the text that it stands for (§3.2), which is how the
/// two are told apart here.
#[gpui::test]
fn a_folder_with_hyphens_is_set_like_a_name_in_the_banner(cx: &mut TestAppContext) {
    let mut screen = open("facts-hyphens", cx);
    let as_name: &'static str = format!("tip in {:?}", features_name()).leak();
    screen.view.update(screen.cx, |view, cx| {
        view.set_blocked(Some(Path::new("/a-b/c-d/e-f/g-h/downloads-of-today")));
        cx.notify();
    });
    screen.cx.run_until_parked();
    let banner = screen.place("banner");
    // On its text, which is shortened.
    let on_text = point(banner.left() + px(SP_16 * 4.), banner.center().y);
    screen
        .cx
        .simulate_mouse_move(on_text, None, Modifiers::default());
    screen.cx.executor().advance_clock(Duration::from_secs(1));
    screen.cx.run_until_parked();
    assert!(screen.has_drawn(as_name), "the banner");
}

#[gpui::test]
fn the_tooltip_of_a_failure_has_narrow_hyphens(cx: &mut TestAppContext) {
    let mut screen = open("facts-drm", cx);
    screen.show_stopped("film", failed(), with_failure(FailureKind::Drm));
    let as_name: &'static str = format!("tip in {:?}", features_name()).leak();
    assert!(!screen.has_drawn(as_name));
    screen.point_at("hint This video is DRM-protected and can’t be downloaded.");
    screen.cx.executor().advance_clock(Duration::from_secs(1));
    screen.cx.run_until_parked();
    assert!(screen.has_drawn(as_name));
}
