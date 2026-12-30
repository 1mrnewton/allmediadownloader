//! What of a download is on the disk itself.
//!
//! The system takes what is written to a file and brings it to the disk when
//! it sees fit. If the disk is pulled out or the power fails before that, the
//! bytes are gone, and nothing shows it later: the partial file has its full
//! length from the start, with zeros where they should be. So a download goes
//! on only from what the system has said is on the disk.

use std::{
    io,
    sync::{Mutex, MutexGuard, PoisonError},
};

use crate::Segment;

#[derive(Debug, Default)]
pub(crate) struct Synced {
    known: Mutex<Known>,
    /// How a sync has failed, if one has. The system may say so only once
    /// and forget the bytes it could not write, so no later one is believed.
    ///
    /// Locked for as long as a sync takes, so that they come one after the
    /// other.
    failed: Mutex<Option<io::ErrorKind>>,
    /// Each sync waits here to be told how it goes, so that a test has a
    /// slow disk or a broken one. Open when the sender is gone.
    #[cfg(test)]
    pub(crate) gate: Mutex<Option<std::sync::mpsc::Receiver<io::Result<()>>>>,
}

#[derive(Debug, Default)]
struct Known {
    /// The ranges of the file, and how much of each is on the disk.
    segments: Vec<Segment>,
    trust: Trust,
}

/// Whether what was only written counts too.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Trust {
    #[default]
    No,
    /// The disk is there and only slow.
    Yes,
    /// Something went wrong with it. That is for good.
    Never,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Synced {
    /// These are on the disk from an earlier run, or hold nothing yet.
    pub(crate) fn begin(&self, segments: Vec<Segment>) {
        lock(&self.known).segments = segments;
    }

    pub(crate) fn segments(&self) -> Vec<Segment> {
        lock(&self.known).segments.clone()
    }

    /// Has what was written count without a sync, unless something went
    /// wrong with the disk before. If that happens later, this ends.
    pub(crate) fn trust(&self) {
        let trust = &mut lock(&self.known).trust;
        if *trust == Trust::No {
            *trust = Trust::Yes;
        }
    }

    pub(crate) fn distrust(&self) {
        lock(&self.known).trust = Trust::Never;
    }

    pub(crate) fn is_trusted(&self) -> bool {
        lock(&self.known).trust == Trust::Yes
    }

    /// Has `sync` bring to the disk what is `written` by now, if there is
    /// anything new. Blocks for as long as that takes.
    pub(crate) fn sync(
        &self,
        written: impl FnOnce() -> Vec<Segment>,
        sync: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        #[cfg(test)]
        let sync = || self.wait_at_gate().and_then(|()| sync());
        let mut failed = lock(&self.failed);
        if let Some(kind) = *failed {
            return Err(io::Error::new(kind, "the disk lost some of the file"));
        }
        // Before the sync: what is written while it runs may miss it.
        let written = written();
        if written == lock(&self.known).segments {
            return Ok(());
        }
        sync().inspect_err(|e| {
            *failed = Some(e.kind());
            self.distrust();
        })?;
        lock(&self.known).segments = written;
        Ok(())
    }

    #[cfg(test)]
    fn wait_at_gate(&self) -> io::Result<()> {
        let gate = lock(&self.gate);
        let told = gate.as_ref().and_then(|gate| gate.recv().ok());
        told.unwrap_or(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(downloaded: u64) -> Vec<Segment> {
        vec![Segment {
            start: 0,
            end: 99,
            downloaded,
        }]
    }

    #[test]
    fn only_what_the_disk_has_taken_counts() {
        let synced = Synced::default();
        synced.begin(written(10));
        assert_eq!(synced.segments(), written(10));

        // What comes in while a sync runs is for the next one.
        let now = Mutex::new(20);
        let look = || written(*now.lock().expect("a number"));
        let sync = || {
            *now.lock().expect("a number") = 30;
            Ok(())
        };
        synced.sync(look, sync).expect("synced");
        assert_eq!(synced.segments(), written(20));

        synced
            .sync(|| written(20), || panic!("there is nothing new"))
            .expect("nothing to do");
    }

    #[test]
    fn after_a_sync_that_failed_none_is_believed() {
        let synced = Synced::default();
        synced.begin(written(0));
        synced.sync(|| written(20), || Ok(())).expect("synced");
        let full = || Err(io::ErrorKind::StorageFull.into());
        synced.sync(|| written(40), full).expect_err("lost");
        let again = synced.sync(|| written(40), || panic!("not asked again"));
        let error = again.expect_err("still lost");
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(synced.segments(), written(20));
    }
    #[test]
    fn a_disk_is_trusted_until_it_fails_and_never_again() {
        let synced = Synced::default();
        synced.begin(written(0));
        assert!(!synced.is_trusted());
        synced.trust();
        assert!(synced.is_trusted());
        synced.sync(|| written(20), || Ok(())).expect("synced");
        assert!(synced.is_trusted());

        let broken = || Err(io::ErrorKind::NotConnected.into());
        synced.sync(|| written(40), broken).expect_err("lost");
        assert!(!synced.is_trusted());
        synced.trust();
        assert!(!synced.is_trusted());
    }
}
