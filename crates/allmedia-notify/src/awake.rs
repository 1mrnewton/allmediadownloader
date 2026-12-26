//! Keeping the computer awake while there is work.

use std::{
    fmt,
    sync::{
        Arc, Once,
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

use crate::App;

/// Keeps the computer from going to sleep by itself, for as long as somebody
/// holds a [`Guard`].
///
/// The display may still turn off, and the user can still send the computer to
/// sleep or close its lid.
///
/// Where the system refuses, the computer sleeps as it always did. The log says
/// so once, however many guards are taken.
#[derive(Debug)]
pub struct Awake {
    app: App,
    reported: Arc<Once>,
}

/// While it lives the computer does not go to sleep by itself. The end of the
/// process releases it too, also when it is killed.
#[must_use = "the computer may go to sleep once this is dropped"]
pub struct Guard {
    /// Nothing is sent: that it is gone is the message.
    _held: Sender<()>,
}

impl fmt::Debug for Guard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guard").finish_non_exhaustive()
    }
}

impl Awake {
    pub fn new(app: App) -> Self {
        Self {
            app,
            reported: Arc::new(Once::new()),
        }
    }

    /// Asks the system to stay awake, and says why: `Downloading`. The system
    /// shows the reason where it lists what keeps it from sleeping.
    ///
    /// Returns at once. The system hears of it a moment later, and of a dropped
    /// guard too.
    pub fn hold(&self, why: &str) -> Guard {
        let app = self.app;
        let why = why.to_owned();
        self.hold_by(move || {
            keepawake::Builder::default()
                .idle(true)
                .reason(why)
                .app_name(app.name)
                .app_reverse_domain(app.id)
                .create()
        })
    }

    /// `ask` gives something that keeps the computer awake until it is dropped.
    fn hold_by<K, E: fmt::Display>(
        &self,
        ask: impl FnOnce() -> Result<K, E> + Send + 'static,
    ) -> Guard {
        let (held, released) = mpsc::channel();
        let reported = Arc::clone(&self.reported);
        // A thread for each guard: Windows ties the request to the thread that
        // made it, and on Linux the answer comes over D-Bus, which may take its
        // time.
        let thread = thread::Builder::new()
            .name("allmedia-awake".to_owned())
            .spawn(move || {
                match ask() {
                    Ok(kept) => {
                        until_gone(&released);
                        drop(kept);
                    }
                    Err(error) => report(&reported, &error),
                };
            });
        if let Err(error) = thread {
            report(&self.reported, &error);
        }
        Guard { _held: held }
    }
}

/// Returns when the other end is dropped.
fn until_gone(released: &Receiver<()>) {
    // The only possible answer is that nobody can send any more.
    let _ = released.recv();
}

fn report(reported: &Once, error: &dyn fmt::Display) {
    reported.call_once(|| {
        tracing::warn!(%error, "the computer may go to sleep during downloads");
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Only ends a test that hangs.
    const LIMIT: Duration = Duration::from_secs(60);

    const APP: App = App {
        name: "Test",
        id: "invalid.test",
    };

    /// Stands for the system's request: says when it is dropped, and where.
    struct Kept(Sender<thread::ThreadId>);

    impl Drop for Kept {
        fn drop(&mut self) {
            let _ = self.0.send(thread::current().id());
        }
    }

    #[test]
    fn it_is_kept_as_long_as_the_guard() {
        let awake = Awake::new(APP);
        let (asked, was_asked) = mpsc::channel();
        let (drops, dropped) = mpsc::channel();
        let guard = awake.hold_by(move || {
            let _ = asked.send(thread::current().id());
            Ok::<_, String>(Kept(drops))
        });
        let thread = was_asked.recv_timeout(LIMIT).expect("it is asked for");
        assert!(dropped.try_recv().is_err());

        drop(guard);
        // On the thread that asked for it, which Windows needs.
        assert_eq!(dropped.recv_timeout(LIMIT), Ok(thread));
    }

    #[test]
    fn a_guard_that_is_gone_before_the_system_answers() {
        let awake = Awake::new(APP);
        let (answer, answers) = mpsc::channel::<()>();
        let (drops, dropped) = mpsc::channel();
        let guard = awake.hold_by(move || {
            answers.recv().expect("the test answers");
            Ok::<_, String>(Kept(drops))
        });
        // Doesn't wait for the system, or this would hang.
        drop(guard);
        answer.send(()).expect("the thread is there");
        assert!(dropped.recv_timeout(LIMIT).is_ok());
    }
    /// An error that says when it was dealt with.
    struct Refused(Sender<()>);

    impl fmt::Display for Refused {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("refused")
        }
    }

    impl Drop for Refused {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn a_system_that_refuses_is_no_failure() {
        let awake = Awake::new(APP);
        for _ in 0..2 {
            let (deals, dealt) = mpsc::channel();
            let guard = awake.hold_by(move || Err::<(), _>(Refused(deals)));
            assert_eq!(dealt.recv_timeout(LIMIT), Ok(()));
            // Said the first time, and `Once` sees to it that it stays at that.
            assert!(awake.reported.is_completed());
            drop(guard);
        }
    }
}
