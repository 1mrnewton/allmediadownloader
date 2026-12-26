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
    #[cfg(test)]
    let hold = tests::HOLD.try_with(Clone::clone).ok();
    let done = tokio::task::spawn_blocking(move || {
        // It may have waited for a thread for a while.
        wanted.check()?;
        #[cfg(test)]
        if let Some(began) = &hold {
            tests::hold(began);
        }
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

    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    use super::*;
    use crate::{
        FetchOptions, StreamRequest, dash, fetch,
        support::{Reply, Server, folder, net, playlist},
    };

    /// Far longer than anything here takes on a busy machine.
    const LONG: Duration = Duration::from_secs(120);

    /// Lets go of a piece of work that is held, when used or dropped.
    type Go = mpsc::Sender<()>;

    tokio::task_local! {
        /// Set for a task whose work aside is to be held at its start. Each
        /// piece of work says here that it began, and with what to let it go.
        pub(super) static HOLD: UnboundedSender<Go>;
    }

    /// Says that a piece of work began, and waits until it is let go. On the
    /// thread that does the work, so nothing else happens there.
    pub(super) fn hold(began: &UnboundedSender<Go>) {
        let (go, wait) = mpsc::channel();
        if began.send(go).is_ok() {
            let _ = wait.recv_timeout(LONG);
        }
    }

    async fn next(asides: &mut UnboundedReceiver<Go>) -> Go {
        let next = tokio::time::timeout(LONG, asides.recv()).await;
        next.expect("work put aside").expect("a fetch that reads")
    }

    /// The word to stop comes while a text is read, on a runtime with one
    /// thread: nothing else could run if that thread were the one that reads.
    /// The reading stands still all the while, so it is not over before.
    #[tokio::test]
    async fn a_cancel_is_heard_while_a_text_is_read() {
        let server = Server::start(|request| match request.path() {
            "/v.m3u8" => playlist("#EXTM3U\n#EXTINF:4,\ns\n#EXT-X-ENDLIST\n"),
            "/v.mpd" => Reply::ok(
                "<MPD mediaPresentationDuration='PT4S'><Period>\
                 <AdaptationSet mimeType='video/mp4'><Representation id='v'>\
                 <SegmentTemplate media='s$Number$' duration='4'/>\
                 </Representation></AdaptationSet></Period></MPD>",
            ),
            _ => Reply::status(404),
        })
        .await;
        let (net, folder) = (net(), folder("aside").join("video"));
        for is_dash in [false, true] {
            // Held once as the text is read, and once as the pieces are listed.
            for before in 0..2 {
                let (began, mut asides) = unbounded_channel();
                let options = FetchOptions::default();
                let fetching = HOLD.scope(began, async {
                    if is_dash {
                        let request = StreamRequest::new(server.url("/v.mpd"));
                        dash::fetch(&net, &request, "v", &folder, &options).await
                    } else {
                        let request = StreamRequest::new(server.url("/v.m3u8"));
                        fetch(&net, &request, &folder, &options).await
                    }
                });
                let stopping = async {
                    for _ in 0..before {
                        drop(next(&mut asides).await);
                    }
                    let held = next(&mut asides).await;
                    options.cancel.cancel();
                    held
                };
                let (ended, held) = tokio::join!(fetching, stopping);
                let case = format!("dash {is_dash}, {before} let go");
                assert!(
                    matches!(ended, Err(StreamError::Cancelled)),
                    "{case}: {ended:?}"
                );
                held.send(())
                    .unwrap_or_else(|_| panic!("{case}: it was over"));
                assert!(!folder.exists(), "{case}");
            }
        }
        // Nobody was asked for a piece.
        assert_eq!(server.requests().len(), 4);
        std::fs::remove_dir_all(folder.parent().expect("a folder")).expect("cleaned up");
    }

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
        let (began, mut asides) = unbounded_channel();
        let work = HOLD.scope(
            began,
            aside(move |wanted| {
                while wanted.check().is_ok() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let _ = tell.send(());
                Ok(())
            }),
        );
        // Given up once it has begun, however long it takes to get a thread.
        tokio::select! {
            ended = work => panic!("it ended by itself: {ended:?}"),
            go = next(&mut asides) => drop(go),
        }
        let seen = tokio::task::spawn_blocking(move || told.recv_timeout(LONG));
        seen.await.expect("no panic").expect("the work ended");
    }
}
