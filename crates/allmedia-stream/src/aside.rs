//! Long work without I/O, kept off the task that asked for it.
//!
//! Reading a playlist near the size limit takes a good part of a second, and
//! many times that in a debug build. On the task itself that would hold up
//! everything else on its thread, the caller's word to stop included.

use std::{
    panic,
    sync::{Arc, Weak},
};

use crate::StreamError;

/// Tells a piece of work whether anybody still waits for it.
#[derive(Debug, Clone)]
pub(crate) struct Wanted(Weak<()>);

impl Wanted {
    /// # Errors
    ///
    /// [`StreamError::Cancelled`] when nobody waits any more. Nobody sees
    /// it; it ends the work.
    pub(crate) fn check(&self) -> Result<(), StreamError> {
        if self.0.strong_count() == 0 {
            return Err(StreamError::Cancelled);
        }
        Ok(())
    }

    /// Runs `work` here and now, as work that is waited for.
    #[cfg(test)]
    pub(crate) fn always<T>(work: impl FnOnce(&Self) -> T) -> T {
        let waiting = Arc::new(());
        work(&Self(Arc::downgrade(&waiting)))
    }
}

/// Runs `work` on the blocking pool and waits for its result.
///
/// A caller that is dropped while it waits is gone at once. The work goes on
/// until it looks at [`Wanted::check`] again or ends.
pub(crate) async fn aside<T: Send + 'static>(
    work: impl FnOnce(&Wanted) -> Result<T, StreamError> + Send + 'static,
) -> Result<T, StreamError> {
    let waiting = Arc::new(());
    let wanted = Wanted(Arc::downgrade(&waiting));
    let done = tokio::task::spawn_blocking(move || {
        // It may have waited for a thread for a while.
        wanted.check()?;
        work(&wanted)
    });
    let result = done.await;
    drop(waiting);
    match result {
        Ok(result) => result,
        Err(error) if error.is_panic() => panic::resume_unwind(error.into_panic()),
        // The runtime is shutting down.
        Err(_) => Err(StreamError::Cancelled),
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, time::Duration};

    use super::*;

    #[tokio::test]
    async fn work_is_waited_for_and_hands_back_its_result() {
        let result = aside(|wanted| {
            wanted.check()?;
            Ok(7)
        });
        assert_eq!(result.await.expect("a result"), 7);
        let failed = aside(|_| Err::<(), _>(StreamError::Live)).await;
        assert!(matches!(failed, Err(StreamError::Live)));
    }

    #[tokio::test]
    async fn work_nobody_waits_for_any_more_is_told_so() {
        let (tell, told) = mpsc::channel();
        let work = aside(move |wanted| {
            while wanted.check().is_ok() {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = tell.send(());
            Ok(())
        });
        let given_up = tokio::time::timeout(Duration::from_millis(50), work).await;
        assert!(given_up.is_err());
        let seen = tokio::task::spawn_blocking(move || told.recv_timeout(Duration::from_secs(60)));
        seen.await.expect("no panic").expect("the work ended");
    }
}
