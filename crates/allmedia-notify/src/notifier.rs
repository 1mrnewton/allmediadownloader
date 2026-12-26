//! The thread that shows notifications, so that nobody waits for the system.

use std::{
    any::Any,
    collections::VecDeque,
    error::Error,
    fmt,
    panic::{self, AssertUnwindSafe},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::Instant,
};

use crate::{Batches, Event, Note};

/// So many notifications given to [`Notifier::show`] wait at most. One more
/// takes the place of the oldest.
pub const WAITING: usize = 4;

/// Shows a notification: [`System`](crate::System), or a closure in tests.
pub trait Shows {
    /// May take as long as the system takes; the [`Notifier`] calls it on a
    /// thread of its own. If it panics, the notification counts as not shown, and
    /// the next one is tried as usual.
    fn show(&self, note: Note) -> Result<(), Unavailable>;
}

impl<F: Fn(Note) -> Result<(), Unavailable>> Shows for F {
    fn show(&self, note: Note) -> Result<(), Unavailable> {
        self(note)
    }
}

/// Why a notification was not shown.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unavailable {
    /// macOS shows notifications of apps only, and this program was not started
    /// from an app bundle.
    NoBundle,
    /// The user has not allowed the app to show any.
    NotAllowed,
    /// The system could not show it, in its own words.
    System(String),
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBundle => f.write_str("the program was not started from an app bundle"),
            Self::NotAllowed => f.write_str("the user has not allowed them"),
            Self::System(message) => f.write_str(message),
        }
    }
}

impl Error for Unavailable {}

/// Takes what happens and shows the notifications that follow from it.
///
/// No call waits for the system. While it hangs over one notification, what
/// happens meanwhile is counted in one batch, so at most that batch and
/// [`WAITING`] others are waiting, however long it takes.
///
/// Dropping it ends the thread. What was still waiting is not shown.
pub struct Notifier {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    batches: Batches,
    waiting: VecDeque<Note>,
    unavailable: Option<Unavailable>,
    closed: bool,
}

impl Notifier {
    /// Never fails: without a thread there are no notifications, and
    /// [`unavailable`](Self::unavailable) says so.
    pub fn start(shows: impl Shows + Send + 'static) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        let of_thread = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("allmedia-notify".to_owned())
            .spawn(move || of_thread.run(&shows));
        if let Err(error) = thread {
            tracing::warn!(%error, "no notifications: couldn't start their thread");
            shared.lock().unavailable = Some(Unavailable::System(error.to_string()));
        }
        Self { shared }
    }

    /// Something happened, now.
    pub fn event(&self, event: Event) {
        self.event_at(event, Instant::now());
    }

    fn event_at(&self, event: Event, now: Instant) {
        self.shared.change(|state| state.batches.event(event, now));
    }

    /// Shows one notification at once, wherever the window is.
    pub fn show(&self, note: Note) {
        self.shared.change(|state| {
            if state.waiting.len() == WAITING {
                state.waiting.pop_front();
            }
            state.waiting.push_back(note);
        });
    }

    /// Why the last notification was not shown. `None` if it was, and as long
    /// as the system has not answered: on macOS that takes until the user has
    /// said whether the app may show any.
    pub fn unavailable(&self) -> Option<Unavailable> {
        self.shared.lock().unavailable.clone()
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        // The thread is not waited for: it may hang in the system.
        self.shared.change(|state| state.closed = true);
    }
}

impl fmt::Debug for Notifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Notifier").finish_non_exhaustive()
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.lock());
        self.changed.notify_one();
    }

    fn run(&self, shows: &impl Shows) {
        let mut failing = false;
        let mut state = self.lock();
        while !state.closed {
            let now = Instant::now();
            if let Some(note) = state.next(now) {
                drop(state);
                let shown = show(shows, note);
                if let Err(why) = &shown
                    && !failing
                {
                    tracing::warn!(%why, "notifications are not shown");
                }
                failing = shown.is_err();
                state = self.lock();
                state.unavailable = shown.err();
                continue;
            }
            state = match state.batches.due() {
                Some(due) => {
                    let rest = due.saturating_duration_since(now);
                    let woken = self.changed.wait_timeout(state, rest);
                    woken.unwrap_or_else(PoisonError::into_inner).0
                }
                None => {
                    let woken = self.changed.wait(state);
                    woken.unwrap_or_else(PoisonError::into_inner)
                }
            };
        }
    }
}

/// A panic must not end the thread: every later notification would be lost, and
/// nobody would hear of it.
fn show(shows: &impl Shows, note: Note) -> Result<(), Unavailable> {
    // What a panic leaves half done is in `shows`, not in the notifier, and the
    // next call finds out whether it still works.
    panic::catch_unwind(AssertUnwindSafe(|| shows.show(note)))
        .unwrap_or_else(|panic| Err(Unavailable::System(message(&*panic).to_owned())))
}

fn message(panic: &(dyn Any + Send)) -> &str {
    let text = panic.downcast_ref::<&str>().copied();
    text.or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("showing it panicked")
}

impl State {
    fn next(&mut self, now: Instant) -> Option<Note> {
        self.waiting.pop_front().or_else(|| self.batches.take(now))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::mpsc::{self, Receiver, Sender},
        time::Duration,
    };

    use super::*;

    /// Only ends a test that hangs.
    const LIMIT: Duration = Duration::from_secs(60);

    fn note(title: &str) -> Note {
        Note::new(title, "")
    }

    fn finished(name: &str) -> Event {
        let name = name.to_owned();
        Event::Finished { name, size: None }
    }

    /// So long ago that a batch from then is over.
    fn long_ago() -> Instant {
        Instant::now() - 2 * crate::LONGEST
    }

    /// A system that takes each notification and holds on to it until it is
    /// told what to answer.
    struct Slow {
        taken: Receiver<Note>,
        answer: Sender<Result<(), Unavailable>>,
    }

    impl Slow {
        fn start() -> (Notifier, Self) {
            let (take, taken) = mpsc::channel();
            let (answer, answers) = mpsc::channel();
            let notifier = Notifier::start(move |note| {
                take.send(note).expect("the test listens");
                answers.recv().expect("the test answers")
            });
            (notifier, Self { taken, answer })
        }

        fn takes(&self) -> String {
            let note = self.taken.recv_timeout(LIMIT).expect("a notification");
            note.title().to_owned()
        }

        fn answers(&self, answer: Result<(), Unavailable>) {
            self.answer.send(answer).expect("the thread is there");
        }
    }

    #[test]
    fn what_happens_is_shown() {
        let (notifier, system) = Slow::start();
        notifier.event_at(finished("a.zip"), long_ago());
        assert_eq!(system.takes(), "a.zip");
        system.answers(Ok(()));

        // A batch that is not over yet is waited for.
        notifier.event(finished("b.zip"));
        assert_eq!(system.takes(), "b.zip");
        system.answers(Ok(()));

        notifier.show(note("Hello"));
        assert_eq!(system.takes(), "Hello");
        system.answers(Ok(()));
    }

    #[test]
    fn a_system_that_hangs_holds_up_nobody_and_little_waits_for_it() {
        let (notifier, system) = Slow::start();
        notifier.show(note("first"));
        assert_eq!(system.takes(), "first");

        // It has the first one and does not answer. All of this returns.
        for i in 0..1000 {
            notifier.event_at(finished(&format!("{i}.jpg")), long_ago());
            notifier.show(note(&format!("note {i}")));
        }
        assert_eq!(notifier.shared.lock().waiting.len(), WAITING);
        assert!(system.taken.try_recv().is_err());

        system.answers(Ok(()));
        let expected = [
            "note 996",
            "note 997",
            "note 998",
            "note 999",
            "1,000 downloads finished",
        ];
        for title in expected {
            assert_eq!(system.takes(), title);
            system.answers(Ok(()));
        }
        // Nothing else was waiting: the next one is the next one.
        notifier.show(note("last"));
        assert_eq!(system.takes(), "last");
        system.answers(Ok(()));
    }

    #[test]
    fn dropping_it_does_not_wait_and_ends_the_thread() {
        let (notifier, system) = Slow::start();
        notifier.show(note("first"));
        assert_eq!(system.takes(), "first");
        notifier.show(note("second"));
        drop(notifier);

        system.answers(Ok(()));
        // The thread has let go of the closure without showing the second.
        assert_eq!(
            system.taken.recv_timeout(LIMIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn why_the_last_one_was_not_shown() {
        let (notifier, system) = Slow::start();
        assert_eq!(notifier.unavailable(), None);

        // An answer is known when the next notification is taken.
        notifier.show(note("1"));
        assert_eq!(system.takes(), "1");
        notifier.show(note("2"));
        system.answers(Err(Unavailable::NotAllowed));
        assert_eq!(system.takes(), "2");
        assert_eq!(notifier.unavailable(), Some(Unavailable::NotAllowed));

        notifier.show(note("3"));
        system.answers(Ok(()));
        assert_eq!(system.takes(), "3");
        assert_eq!(notifier.unavailable(), None);
        system.answers(Ok(()));
    }

    #[test]
    fn a_system_that_panics_is_tried_again() {
        let (take, taken) = mpsc::channel();
        let (panics, panicked) = mpsc::channel::<Box<dyn Any + Send>>();
        let notifier = Notifier::start(move |_| {
            take.send(()).expect("the test listens");
            match panicked.recv() {
                // Not `panic!`, which would print it among the results.
                Ok(with) => panic::resume_unwind(with),
                Err(_) => Ok(()),
            }
        });
        let ways: [(Box<dyn Any + Send>, &str); 3] = [
            (Box::new("no thread"), "no thread"),
            (Box::new("no thread".to_owned()), "no thread"),
            (Box::new(3), "showing it panicked"),
        ];
        notifier.show(note("first"));
        assert_eq!(taken.recv_timeout(LIMIT), Ok(()));
        for (with, why) in ways {
            // What became of one is known when the next one is taken.
            notifier.show(note("next"));
            panics.send(with).expect("the thread is there");
            assert_eq!(taken.recv_timeout(LIMIT), Ok(()));
            let why = Unavailable::System(why.to_owned());
            assert_eq!(notifier.unavailable(), Some(why));
        }

        // From here on it works again.
        drop(panics);
        notifier.show(note("last"));
        assert_eq!(taken.recv_timeout(LIMIT), Ok(()));
        notifier.show(note("the one after"));
        assert_eq!(taken.recv_timeout(LIMIT), Ok(()));
        assert_eq!(notifier.unavailable(), None);
    }
}
