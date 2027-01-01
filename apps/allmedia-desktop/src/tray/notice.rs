//! The one time the user is told that the app goes on without its window
//! (§5.22). A notification says it when the window goes, and where there can be
//! none, a toast says it when the window is back. Never again after that: a
//! file in the data folder remembers it.

use std::{
    fs,
    path::{Path, PathBuf},
};

use tracing::warn;

/// The file is empty. That it is there says all.
const FILE: &str = "told-of-background";

#[derive(Debug)]
pub(super) struct Notice {
    file: PathBuf,
    state: State,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// The app has not gone on without its window so far.
    NotYet,
    /// It has, and the user has not heard of it.
    Due,
    Said,
}

impl Notice {
    /// `data` is the data folder.
    pub(super) fn new(data: &Path) -> Self {
        let file = data.join(FILE);
        let state = if file.exists() {
            State::Said
        } else {
            State::NotYet
        };
        Self { file, state }
    }

    /// The window has gone, and the app goes on. Whether that is the first
    /// time, so that it is to be said.
    pub(super) fn went_on(&mut self) -> bool {
        let is_first = self.state == State::NotYet;
        if is_first {
            self.state = State::Due;
        }
        is_first
    }

    /// Whether it is to be said now. It counts as said from here on.
    pub(super) fn take(&mut self) -> bool {
        if self.state != State::Due {
            return false;
        }
        self.state = State::Said;
        // It is said once more after the next start then, and that is all.
        if let Err(e) = fs::write(&self.file, "") {
            warn!("can't remember that the user was told of the background: {e}");
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folders;

    #[test]
    fn it_is_said_once_and_only_after_the_app_went_on() {
        let folders = Folders::new("notice");
        let data = &folders.0.data;
        let mut notice = Notice::new(data);
        assert!(!notice.take());
        assert!(notice.went_on());
        assert!(!notice.went_on());
        assert!(notice.take());
        assert!(!notice.went_on());
        assert!(!notice.take());

        // Nor after the next start.
        let mut notice = Notice::new(data);
        assert!(!notice.went_on());
        assert!(!notice.take());
    }

    #[test]
    fn one_that_was_not_said_is_still_to_be_said_after_a_start() {
        let folders = Folders::new("notice-due");
        let mut notice = Notice::new(&folders.0.data);
        notice.went_on();
        drop(notice);
        let mut notice = Notice::new(&folders.0.data);
        notice.went_on();
        assert!(notice.take());
    }
}
