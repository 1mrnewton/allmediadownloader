//! What the tests of this app share.

use std::{
    fs,
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};

use allmedia_core::{CoreHandle, JobView};
use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point, VisualTestContext};

use crate::{
    paths::{Paths, SaveFolder},
    quit::wait_for,
};

/// Long enough for anything that is going to happen.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

/// Where tests write. It is in the build's output, which nothing has to keep.
/// Its name is short, as the path of a socket has to be.
pub(crate) fn room() -> PathBuf {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2);
    let room = project.unwrap().join("target").join("t");
    fs::create_dir_all(&room).unwrap();
    room
}

/// The app's folders for one test, deleted when it passes.
pub(crate) struct Folders(pub(crate) Places);

pub(crate) struct Places {
    pub(crate) data: PathBuf,
    pub(crate) downloads: PathBuf,
}

impl Places {
    /// As the app finds them on a system that has them there.
    pub(crate) fn paths(&self) -> Paths {
        Paths {
            data: self.data.clone(),
            downloads: SaveFolder {
                system: self.downloads.clone(),
                given: None,
            },
        }
    }
}

impl Folders {
    pub(crate) fn new(name: &str) -> Self {
        let dir = room().join(format!("{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        let paths = Places {
            data: dir.join("data"),
            downloads: dir.join("downloads"),
        };
        fs::create_dir_all(&paths.data).unwrap();
        Self(paths)
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        // A core that is stopping, or a test beside this one that logs a
        // line, may add a file while the folder is being emptied.
        for _ in 0..100 {
            if fs::remove_dir_all(self.0.data.parent().unwrap()).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The one download in the list.
pub(crate) fn only_job(core: &CoreHandle) -> JobView {
    let mut jobs = wait_for(core.list(), PATIENCE).unwrap().unwrap();
    assert_eq!(jobs.len(), 1);
    jobs.remove(0)
}

pub(crate) fn wait_until(what: &str, holds: impl Fn() -> bool) {
    let until = Instant::now() + PATIENCE;
    while !holds() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Clicks twice at a place, as a double click. The window is drawn after each
/// step, so the second click meets what the first one has left there.
pub(crate) fn double_click(at: Point<Pixels>, cx: &mut VisualTestContext) {
    for click_count in [1, 2] {
        cx.simulate_event(MouseDownEvent {
            position: at,
            button: MouseButton::Left,
            click_count,
            ..MouseDownEvent::default()
        });
        cx.simulate_event(MouseUpEvent {
            position: at,
            button: MouseButton::Left,
            click_count,
            ..MouseUpEvent::default()
        });
    }
}
