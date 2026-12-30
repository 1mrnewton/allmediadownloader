//! Looking now and then whether the partial file is still there.
//!
//! The system goes on writing to a file that was deleted, or that another
//! one has taken the place of, without a word. A download that doesn't look
//! fetches all of it for nothing.

use std::{fmt, io, sync::Arc, time::Duration};

use tokio::task::JoinHandle;

use crate::file::PartFile;

/// How long a disk has to say whether the partial file is there, until the
/// next time.
const LOOK: Duration = Duration::from_secs(1);

/// Says whether the file is where it was opened. Blocks.
type Look = dyn Fn() -> io::Result<bool> + Send + Sync;

/// Asks the disk whether the partial file is where it was opened, and doesn't
/// wait long for the answer. A disk on the network that has gone may never
/// give one, so it is asked again only after it has answered.
pub(crate) struct Watch {
    look: Arc<Look>,
    limit: Duration,
    asked: Option<JoinHandle<io::Result<bool>>>,
}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Watch")
    }
}

impl Watch {
    /// `grows`: the file gets longer as it is written to.
    pub(crate) fn new(file: &PartFile, grows: bool) -> Self {
        // A look that takes long keeps no file open that nobody else needs.
        let file = file.downgrade();
        let look = move || match file.upgrade() {
            Some(file) => file.is_in_place(grows),
            None => Err(io::ErrorKind::Interrupted.into()),
        };
        Self::with(look, LOOK)
    }

    fn with(look: impl Fn() -> io::Result<bool> + Send + Sync + 'static, limit: Duration) -> Self {
        Self {
            look: Arc::new(look),
            limit,
            asked: None,
        }
    }

    /// `None`: the disk takes its time, which says nothing about the file.
    pub(crate) async fn is_in_place(&mut self) -> Option<io::Result<bool>> {
        let mut asked = self.asked.take().unwrap_or_else(|| {
            let look = self.look.clone();
            tokio::task::spawn_blocking(move || look())
        });
        match tokio::time::timeout(self.limit, &mut asked).await {
            Ok(answer) => Some(answer.unwrap_or_else(|e| Err(io::Error::other(e)))),
            Err(_) => {
                self.asked = Some(asked);
                None
            }
        }
    }

    /// Whether it is certain that the file isn't there any more.
    pub(crate) async fn is_gone(&mut self) -> bool {
        matches!(self.is_in_place().await, Some(Ok(false)))
    }

    /// Looks `every` so often, and returns when the file isn't there any more.
    pub(crate) async fn gone(&mut self, every: Duration) {
        loop {
            tokio::time::sleep(every).await;
            if self.is_gone().await {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc};

    use super::*;

    #[tokio::test]
    async fn a_look_that_takes_long_is_no_evidence_and_is_not_repeated() {
        let (tell, told) = mpsc::channel();
        let looks = Arc::new(Mutex::new(0));
        let (told, count) = (Mutex::new(told), looks.clone());
        let look = move || {
            *count.lock().expect("a number") += 1;
            let told = told.lock().expect("a channel");
            told.recv().expect("an answer")
        };
        let mut watch = Watch::with(look, Duration::from_millis(20));
        for _ in 0..3 {
            assert!(!watch.is_gone().await);
        }
        assert!(*looks.lock().expect("a number") <= 1, "still the first one");

        watch.limit = Duration::from_secs(120);
        for (answer, is_gone) in [
            (Ok(true), false),
            (Err(io::ErrorKind::PermissionDenied.into()), false),
            (Ok(false), true),
        ] {
            tell.send(answer).expect("somebody asks");
            assert_eq!(watch.is_gone().await, is_gone);
        }
        assert_eq!(*looks.lock().expect("a number"), 3);
    }
}
