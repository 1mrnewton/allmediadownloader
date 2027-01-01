//! A disk that keeps whoever asks something of it waiting, for tests: of this
//! crate's users too, which is why it is behind a feature of its own.
//!
//! It is made for one folder. Tests that run side by side in one process, each
//! in a folder of its own, have nothing of each other's.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
};

use tokio::sync::watch;

/// What a slow disk is slow at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slow {
    /// Bringing what was written to a partial file to the disk itself.
    Sync,
    /// Reading a partial file, to see whose it is.
    Read,
}

/// Holds up all that a disk is slow at, from [`hold`] until this is dropped.
#[derive(Debug)]
pub struct SlowDisk {
    gate: Arc<Gate>,
}

#[derive(Debug)]
struct Gate {
    slow: Slow,
    folder: PathBuf,
    is_open: Mutex<bool>,
    opened: Condvar,
    /// How many have come to it.
    asked: watch::Sender<usize>,
}

static GATES: Mutex<Vec<Arc<Gate>>> = Mutex::new(Vec::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// From now on, whatever is `slow` waits for the files in `folder` and in the
/// folders in it. The path is taken as it is: links are not followed.
pub fn hold(slow: Slow, folder: impl Into<PathBuf>) -> SlowDisk {
    let gate = Arc::new(Gate {
        slow,
        folder: folder.into(),
        is_open: Mutex::new(false),
        opened: Condvar::new(),
        asked: watch::Sender::new(0),
    });
    lock(&GATES).push(gate.clone());
    SlowDisk { gate }
}

impl SlowDisk {
    /// Returns once `n` have had to wait.
    pub async fn is_asked(&self, n: usize) {
        let mut asked = self.gate.asked.subscribe();
        // The sender is in this, so it can't be gone.
        let _ = asked.wait_for(|asked| *asked >= n).await;
    }
}

impl Drop for SlowDisk {
    fn drop(&mut self) {
        lock(&GATES).retain(|gate| !Arc::ptr_eq(gate, &self.gate));
        *lock(&self.gate.is_open) = true;
        self.gate.opened.notify_all();
    }
}

/// Blocks for as long as the disk with `path` is held.
pub(crate) fn wait(slow: Slow, path: &Path) {
    let is_held = |gate: &&Arc<Gate>| gate.slow == slow && path.starts_with(&gate.folder);
    let Some(gate) = lock(&GATES).iter().find(is_held).cloned() else {
        return;
    };
    gate.asked.send_modify(|asked| *asked += 1);
    let mut is_open = lock(&gate.is_open);
    while !*is_open {
        is_open = (gate.opened.wait(is_open)).unwrap_or_else(PoisonError::into_inner);
    }
}
