//! The `tracing` side: which events are wanted, and handing each one on.

use std::{
    io::{self, Write},
    num::NonZeroU64,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use tracing::{
    Event, Level, Metadata, Subscriber,
    level_filters::LevelFilter,
    span::{Attributes, Id, Record},
};

use crate::{Config, file::CappedFile, line::line};

/// The start of the target of every crate of ours.
const OURS: &str = "allmedia";

#[derive(Debug)]
pub(crate) struct FileLog {
    level: Level,
    stderr: bool,
    file: Mutex<CappedFile>,
    /// Spans are not written, but each needs an id of its own.
    next_span: AtomicU64,
}

impl FileLog {
    pub(crate) fn open(config: &Config) -> io::Result<Self> {
        Ok(Self {
            level: config.level,
            stderr: config.stderr,
            file: Mutex::new(CappedFile::open(&config.file, config.max_size)?),
            next_span: AtomicU64::new(1),
        })
    }
}

impl Subscriber for FileLog {
    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        let lowest = if meta.target().starts_with(OURS) {
            self.level
        } else {
            self.level.min(Level::WARN)
        };
        meta.is_event() && *meta.level() <= lowest
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.level.into())
    }

    fn event(&self, event: &Event<'_>) {
        // Built before the lock is taken: formatting a value runs its own
        // code, which may be slow or log something itself.
        let line = line(event, SystemTime::now());
        self.file
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(&line);
        if self.stderr {
            // Not `eprint!`, which panics when stderr is closed.
            let _ = io::stderr().write_all(line.as_bytes());
        }
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        let id = self.next_span.fetch_add(1, Ordering::Relaxed);
        Id::from_non_zero_u64(NonZeroU64::new(id).unwrap_or(NonZeroU64::MIN))
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, thread};

    use tracing::{Dispatch, debug, dispatcher::with_default, error, info, info_span, trace, warn};

    use super::*;
    use crate::{file::older, testing::Folder};

    fn dispatch(config: &Config) -> Dispatch {
        Dispatch::new(FileLog::open(config).unwrap())
    }

    /// The lines without their times, each checked to have one.
    fn lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| {
                let (time, rest) = line.split_once(' ').unwrap();
                assert_eq!(time.len(), "2026-12-25T09:55:19.123Z".len(), "{line}");
                assert!(time.ends_with('Z'), "{line}");
                rest.to_owned()
            })
            .collect()
    }

    #[test]
    fn a_line_has_level_target_message_and_fields() {
        let folder = Folder::new("fields");
        with_default(&dispatch(&Config::new(folder.log())), || {
            info!(target: "allmedia_x", jobs = 4, total = ?Some(9), "core {}", "loaded");
            warn!(target: "allmedia_x", name = "a b.mp4", path = ?"c\nd", empty = "", "two\nlines");
            error!(target: "allmedia_x", ok = true, url = %"https://u:p@h.test/f?token=1");
            let url = url::Url::parse("https://u:p@h.test/f?token=1").unwrap();
            error!(target: "allmedia_x", ?url, n = 1);
        });
        assert_eq!(
            lines(&folder.log()),
            [
                "INFO  allmedia_x core loaded jobs=4 total=Some(9)",
                r#"WARN  allmedia_x two\nlines name="a b.mp4" path="c\nd" empty="""#,
                "ERROR allmedia_x ok=true url=https://h.test/f",
                "ERROR allmedia_x url=\"…\" n=1",
            ]
        );
    }

    #[test]
    fn a_hostile_message_stays_one_line() {
        let folder = Folder::new("hostile");
        with_default(&dispatch(&Config::new(folder.log())), || {
            // A file name from a server: a made-up line, a colour, a bell.
            let name = "a.mp4\r\n2026-12-25T00:00:00.000Z ERROR allmedia_x \u{1b}[31mfake\u{7}";
            info!(target: "allmedia_x", name, "saving {name}");
            info!(target: "allmedia_x", name = "a\" ok=\"b", "next");
        });
        let text = fs::read_to_string(folder.log()).unwrap();
        assert!(!text.contains(['\r', '\u{1b}', '\u{7}']), "{text:?}");
        let lines = lines(&folder.log());
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].starts_with(r"INFO  allmedia_x saving a.mp4\r\n2026-"));
        assert_eq!(lines[1], r#"INFO  allmedia_x next name="a\" ok=\"b""#);
    }

    #[test]
    fn a_very_long_line_is_cut() {
        let folder = Folder::new("long");
        with_default(&dispatch(&Config::new(folder.log())), || {
            info!("{}", "é".repeat(50_000));
        });
        let text = fs::read_to_string(folder.log()).unwrap();
        assert!(text.len() < 9000, "{}", text.len());
        assert!(text.ends_with("é…\n"));
    }

    #[test]
    fn events_below_the_level_are_left_out() {
        let folder = Folder::new("levels");
        let say = || {
            trace!("trace");
            debug!("debug");
            info!("info");
            warn!("warn");
            error!("error");
            info!(target: "h2::client", "their info");
            warn!(target: "h2::client", "their warn");
        };
        let written = |level: Level| {
            let file = folder.path().join(format!("{level}.log"));
            let config = Config {
                level,
                ..Config::new(&file)
            };
            with_default(&dispatch(&config), say);
            lines(&file)
                .iter()
                .map(|l| {
                    l.split_once("::")
                        .unwrap()
                        .1
                        .split_once(' ')
                        .unwrap()
                        .1
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(written(Level::ERROR), ["error"]);
        assert_eq!(written(Level::WARN), ["warn", "error", "their warn"]);
        assert_eq!(
            written(Level::INFO),
            ["info", "warn", "error", "their warn"]
        );
        assert_eq!(
            written(Level::DEBUG),
            ["debug", "info", "warn", "error", "their warn"]
        );
    }

    #[test]
    fn spans_are_accepted_and_not_written() {
        let folder = Folder::new("spans");
        with_default(&dispatch(&Config::new(folder.log())), || {
            let outer = info_span!("outer", id = 1);
            let _in = outer.enter();
            info_span!("inner").in_scope(|| info!("inside"));
        });
        assert_eq!(lines(&folder.log()).len(), 1);
    }

    #[test]
    fn at_the_cap_the_file_moves_aside() {
        let folder = Folder::new("cap");
        let config = Config {
            max_size: 1000,
            ..Config::new(folder.log())
        };
        let write = |range: std::ops::Range<i32>| {
            with_default(&dispatch(&config), || {
                for n in range {
                    info!(n, "a line to fill the file with");
                }
            });
        };
        // The size of a file found at the start counts.
        write(0..5);
        assert!(!older(&folder.log()).exists());
        write(5..40);

        let (new, old) = (folder.log(), older(&folder.log()));
        assert!(old.ends_with("test.log.1"));
        for file in [&new, &old] {
            let size = fs::metadata(file).unwrap().len();
            assert!((1..=1000).contains(&size), "{}: {size}", file.display());
        }
        // Together they are the newest lines, with none missing between.
        let mut kept = lines(&old);
        kept.extend(lines(&new));
        let numbers: Vec<usize> = kept
            .iter()
            .map(|l| l.rsplit_once('=').unwrap().1.parse().unwrap())
            .collect();
        assert_eq!(numbers, (40 - numbers.len()..40).collect::<Vec<_>>());
        assert_eq!(fs::read_dir(new.parent().unwrap()).unwrap().count(), 2);
    }

    #[test]
    fn a_line_over_the_cap_is_still_written() {
        let folder = Folder::new("tiny-cap");
        let config = Config {
            max_size: 10,
            ..Config::new(folder.log())
        };
        with_default(&dispatch(&config), || {
            info!("one");
            info!("two");
        });
        assert!(lines(&older(&folder.log()))[0].ends_with("one"));
        assert!(lines(&folder.log())[0].ends_with("two"));
    }

    #[test]
    fn many_threads_write_whole_lines() {
        const THREADS: usize = 8;
        const EACH: usize = 500;
        let folder = Folder::new("threads");
        let dispatch = dispatch(&Config::new(folder.log()));
        thread::scope(|scope| {
            for thread in 0..THREADS {
                let dispatch = dispatch.clone();
                scope.spawn(move || {
                    with_default(&dispatch, || {
                        for n in 0..EACH {
                            info!(target: "allmedia_x", thread, n, "written");
                        }
                    });
                });
            }
        });
        let lines = lines(&folder.log());
        assert_eq!(lines.len(), THREADS * EACH);
        for thread in 0..THREADS {
            let start = format!("INFO  allmedia_x written thread={thread} n=");
            let numbers: Vec<usize> = lines
                .iter()
                .filter_map(|l| l.strip_prefix(&start))
                .map(|n| n.parse().unwrap())
                .collect();
            assert_eq!(numbers, (0..EACH).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_file_that_cannot_be_opened_again_costs_lines_only() {
        let folder = Folder::new("lost");
        let config = Config {
            max_size: 1,
            ..Config::new(folder.log())
        };
        let logs = folder.log().parent().unwrap().to_owned();
        with_default(&dispatch(&config), || {
            info!("before");
            // A file stands where the log's folder was.
            fs::remove_dir_all(&logs).unwrap();
            fs::write(&logs, "").unwrap();
            info!("dropped");
            fs::remove_file(&logs).unwrap();
            fs::create_dir(&logs).unwrap();
            info!("after");
        });
        let lines = lines(&folder.log());
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with("after"));
    }
}
