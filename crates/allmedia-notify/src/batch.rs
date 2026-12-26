//! Which notifications to show, and when. No clock and no system in here: the
//! caller says what time it is.

use std::time::{Duration, Instant};

use crate::{Note, text};

/// So long nothing more happened, and a batch is over.
pub const QUIET: Duration = Duration::from_secs(3);
/// A batch that never comes to rest is shown after this time, counted from its
/// first download; the next one starts a new batch.
pub const LONGEST: Duration = Duration::from_secs(30);

/// Something the decision depends on. Names and reasons may be as a server sent
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A download is complete. `size` in bytes, where it is known.
    Finished { name: String, size: Option<u64> },
    /// A download stopped with an error. `reason` is the sentence of its row.
    Failed { name: String, reason: String },
    /// The app's window came to the front (`true`) or left it, by going behind
    /// another app's window, out of sight, or away.
    Window { in_front: bool },
}

/// Turns events into notifications.
///
/// Downloads that end close together are one notification. A batch starts with
/// the first and is shown once [`QUIET`] has gone by without another, or
/// [`LONGEST`] after its start. So a single download is announced three seconds
/// after its end, and a list of a hundred small files, one a second, in four
/// notifications.
///
/// While the window is in front nothing is shown, and nothing is kept for later:
/// what ends then, and what was waiting when the window came, is on screen.
/// Until the first [`Event::Window`] the window counts as not in front.
#[derive(Debug, Default)]
pub struct Batches {
    in_front: bool,
    open: Option<Batch>,
}

/// However many downloads are in it, it is as small as with one.
#[derive(Debug)]
struct Batch {
    /// The notification if it stays the only download.
    single: Note,
    finished: u64,
    failed: u64,
    start: Instant,
    last: Instant,
}

impl Batches {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn event(&mut self, event: Event, now: Instant) {
        let (name, end) = match event {
            Event::Finished { name, size } => (name, End::Finished(size)),
            Event::Failed { name, reason } => (name, End::Failed(reason)),
            Event::Window { in_front } => {
                self.in_front = in_front;
                if in_front {
                    self.open = None;
                }
                return;
            }
        };
        if self.in_front {
            return;
        }
        let batch = self.open.get_or_insert_with(|| Batch {
            single: single(&name, &end),
            finished: 0,
            failed: 0,
            start: now,
            last: now,
        });
        match end {
            End::Finished(_) => batch.finished += 1,
            End::Failed(_) => batch.failed += 1,
        }
        batch.last = batch.last.max(now);
    }

    /// When [`take`](Self::take) has a notification, if nothing else happens.
    pub fn due(&self) -> Option<Instant> {
        let batch = self.open.as_ref()?;
        Some((batch.last + QUIET).min(batch.start + LONGEST))
    }

    /// The notification of a batch that is over. Its downloads are not
    /// announced again.
    pub fn take(&mut self, now: Instant) -> Option<Note> {
        if self.due()? > now {
            return None;
        }
        self.open.take().map(Batch::into_note)
    }
}

impl Batch {
    fn into_note(self) -> Note {
        let failed = text::count(self.failed);
        match (self.finished, self.failed) {
            (1, 0) | (0, 1) => self.single,
            (finished, 0) => Note::new(&format!("{} finished", text::downloads(finished)), ""),
            (0, failed) => Note::new(&format!("{} failed", text::downloads(failed)), ""),
            (finished, _) => Note::new(
                &format!("{} finished", text::downloads(finished)),
                &format!("{failed} failed"),
            ),
        }
    }
}

/// How a download ended: with its size, or with the reason.
enum End {
    Finished(Option<u64>),
    Failed(String),
}

/// The notification of one download: its name, and how it ended.
fn single(name: &str, end: &End) -> Note {
    let body = match end {
        End::Finished(None) => "Finished".to_owned(),
        End::Finished(Some(bytes)) => format!("Finished · {}", text::size(*bytes)),
        End::Failed(reason) => match text::clean(reason).as_str() {
            "" => "Failed".to_owned(),
            reason => format!("Failed · {reason}"),
        },
    };
    let name = text::clean(name);
    let title = if name.is_empty() {
        "Unnamed download"
    } else {
        &name
    };
    Note::new(title, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB_1_42: u64 = 1_524_713_390;

    /// Batches with a clock of their own.
    struct Test {
        batches: Batches,
        start: Instant,
        now: Instant,
    }

    impl Test {
        fn new() -> Self {
            let start = Instant::now();
            Self {
                batches: Batches::new(),
                start,
                now: start,
            }
        }

        fn finished(&mut self, name: &str) {
            let name = name.to_owned();
            let size = Some(GB_1_42);
            self.batches.event(Event::Finished { name, size }, self.now);
        }

        fn failed(&mut self, name: &str, reason: &str) {
            let (name, reason) = (name.to_owned(), reason.to_owned());
            self.batches.event(Event::Failed { name, reason }, self.now);
        }

        fn window(&mut self, in_front: bool) {
            self.batches.event(Event::Window { in_front }, self.now);
        }

        /// The notification that is due after `ms` more, as title and body.
        fn after(&mut self, ms: u64) -> Option<(String, String)> {
            self.now += Duration::from_millis(ms);
            let note = self.batches.take(self.now)?;
            Some((note.title().to_owned(), note.body().to_owned()))
        }

        /// The only notification there is, however long one waits.
        fn only(&mut self) -> (String, String) {
            let note = self.after(3_600_000).expect("a notification");
            assert_eq!(self.after(3_600_000), None);
            assert_eq!(self.batches.due(), None);
            note
        }
    }

    fn note(title: &str, body: &str) -> (String, String) {
        (title.to_owned(), body.to_owned())
    }

    #[test]
    fn one_download_finished() {
        let mut test = Test::new();
        test.finished("ubuntu-26.04.iso");
        assert_eq!(test.batches.due(), Some(test.start + QUIET));
        assert_eq!(test.after(2_999), None);
        assert_eq!(
            test.after(1),
            Some(note("ubuntu-26.04.iso", "Finished · 1.42 GB"))
        );
        assert_eq!(test.after(3_600_000), None);
    }

    #[test]
    fn a_download_without_a_size_and_an_empty_one() {
        for (size, body) in [(None, "Finished"), (Some(0), "Finished · 0 B")] {
            let mut test = Test::new();
            let name = "a.bin".to_owned();
            test.batches.event(Event::Finished { name, size }, test.now);
            assert_eq!(test.only(), note("a.bin", body));
        }
    }

    #[test]
    fn one_download_failed() {
        let mut test = Test::new();
        test.failed("a.zip", "The file isn’t at this link any more (404).");
        assert_eq!(
            test.only(),
            note(
                "a.zip",
                "Failed · The file isn’t at this link any more (404)."
            )
        );

        let mut test = Test::new();
        test.failed("a.zip", " \n");
        assert_eq!(test.only(), note("a.zip", "Failed"));
    }

    #[test]
    fn five_within_the_time_are_one_notification() {
        let mut test = Test::new();
        for i in 0..5 {
            test.finished(&format!("{i}.zip"));
            assert_eq!(test.after(2_000), None);
        }
        assert_eq!(test.only(), note("5 downloads finished", ""));
    }

    #[test]
    fn five_further_apart_are_five() {
        let mut test = Test::new();
        for i in 0..5 {
            let name = format!("{i}.zip");
            test.finished(&name);
            assert_eq!(test.after(3_000), Some(note(&name, "Finished · 1.42 GB")));
        }
    }

    #[test]
    fn finished_and_failed_mixed() {
        let mut test = Test::new();
        test.failed("a.zip", "No internet connection.");
        test.finished("b.zip");
        test.finished("c.zip");
        assert_eq!(test.only(), note("2 downloads finished", "1 failed"));

        test.finished("a.zip");
        test.failed("b.zip", "No internet connection.");
        assert_eq!(test.only(), note("1 download finished", "1 failed"));

        test.failed("a.zip", "No internet connection.");
        test.failed("b.zip", "No internet connection.");
        assert_eq!(test.only(), note("2 downloads failed", ""));
    }

    #[test]
    fn a_batch_that_never_rests_is_shown_after_a_while() {
        let mut test = Test::new();
        let mut shown = Vec::new();
        for i in 0..100 {
            test.finished(&format!("{i}.jpg"));
            shown.extend(test.after(1_000));
        }
        shown.push(test.only());
        let titles: Vec<&str> = shown.iter().map(|(title, _)| title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "30 downloads finished",
                "30 downloads finished",
                "30 downloads finished",
                "10 downloads finished"
            ]
        );
    }

    #[test]
    fn nothing_while_the_window_is_in_front() {
        let mut test = Test::new();
        test.window(true);
        test.finished("a.zip");
        test.failed("b.zip", "No internet connection.");
        assert_eq!(test.after(3_600_000), None);

        // What was on screen is not told later either.
        test.finished("c.zip");
        test.window(false);
        assert_eq!(test.after(3_600_000), None);

        test.finished("d.zip");
        assert_eq!(test.only(), note("d.zip", "Finished · 1.42 GB"));
    }

    #[test]
    fn what_waits_goes_when_the_window_comes() {
        let mut test = Test::new();
        test.finished("a.zip");
        assert_eq!(test.after(1_000), None);
        test.window(true);
        assert_eq!(test.batches.due(), None);
        test.window(false);
        assert_eq!(test.after(3_600_000), None);

        // Told twice that it is behind: nothing is lost.
        test.finished("b.zip");
        test.window(false);
        assert_eq!(test.only(), note("b.zip", "Finished · 1.42 GB"));
    }

    #[test]
    fn a_name_that_is_not_what_it_seems() {
        let mut test = Test::new();
        test.finished("<b>photo</b>\u{202e}gpj\u{200f}.exe\r\nFinished\u{0}");
        assert_eq!(
            test.only(),
            note("<b>photo</b>gpj.exe Finished", "Finished · 1.42 GB")
        );

        test.failed("a.zip", "Can’t reach \u{202e}moc.elpmaxe\n<a href=x>.");
        assert_eq!(
            test.only(),
            note("a.zip", "Failed · Can’t reach moc.elpmaxe <a href=x>.")
        );

        let gap = "\u{2800}".repeat(30);
        test.finished(&format!("film.mp4{gap}.exe"));
        assert_eq!(test.only(), note("film.mp4 .exe", "Finished · 1.42 GB"));
    }

    #[test]
    fn a_name_that_shows_nothing() {
        let names = [
            "",
            "\u{202e}\n",
            "\u{3164}",
            "\u{2800}\u{2800}",
            "\u{ad}",
            "\u{200d}",
            "\u{e0041}\u{e0042}",
        ];
        for name in names {
            let mut test = Test::new();
            test.finished(name);
            let expected = note("Unnamed download", "Finished · 1.42 GB");
            assert_eq!(test.only(), expected, "{name:?}");
        }

        // The reason of a failure is cleaned the same way.
        let mut test = Test::new();
        test.failed("a.zip", "\u{2800}\u{200d}");
        assert_eq!(test.only(), note("a.zip", "Failed"));
    }

    #[test]
    fn a_name_of_300_characters() {
        let mut test = Test::new();
        test.finished(&format!("{}.mp4", "ü".repeat(296)));
        let (title, body) = test.only();
        assert_eq!(title.chars().count(), text::MAX_TITLE);
        assert!(title.starts_with("üüü"), "{title}");
        assert!(title.ends_with("…üüüüüüüüüüüü.mp4"), "{title}");
        assert_eq!(body, "Finished · 1.42 GB");
    }

    #[test]
    fn a_clock_that_goes_back_does_no_harm() {
        let mut test = Test::new();
        test.now += Duration::from_secs(10);
        test.finished("a.zip");
        test.now = test.start;
        test.finished("b.zip");
        assert_eq!(test.after(12_999), None);
        assert_eq!(test.after(1), Some(note("2 downloads finished", "")));
    }
}
