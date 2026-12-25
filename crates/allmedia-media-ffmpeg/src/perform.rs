//! One operation from beginning to end, on the thread that may wait.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{Arc, Mutex, PoisonError},
};

use allmedia_media::{
    Container, Input, MediaError, MediaOp, MediaOutput, OpKind, StreamDesc, SubtitleFormat, Tags,
};

use crate::{
    NAME, check, comment,
    discovery::Tool,
    job::Control,
    log::Log,
    look::{Look, Seen},
    names::Names,
    plan::{self, Cover, Reader, Source, Track, Wish},
    process::{self, Ended, Fed, Feed, Listeners},
    scratch::Scratch,
};

/// Carries out an operation that [`supports`](crate::support::supports)
/// said yes to. Returns when nothing of it is left but the output.
pub(crate) fn perform(
    tool: &Tool,
    op: &MediaOp,
    control: &Arc<Control>,
) -> Result<MediaOutput, MediaError> {
    let out = op.out();
    let run = Run { tool, control };
    let mut job = Job::read(op, control)?;
    let mut wish = Wish {
        kind: op.kind(),
        out: out.container,
        convert: job.convert,
        tags: job.tags,
        cover: job.cover,
    };
    let mut seen = run.look(&job)?;
    if plan::look_further(&wish, &mut job.sources, &seen) {
        seen = run.look(&job)?;
    }

    let mut tracks = plan::tracks(&wish, &job.sources, &seen)?;
    plan::drop_unwritable(&mut tracks, &tool.encoders);

    let failed = |error: io::Error| MediaError::io(&out.path, error);
    let scratch = Scratch::beside(&out.path).map_err(failed)?;
    let kept = run.kept_cover(&wish, &job, &seen, &out.path)?;
    if let Some((file, picture)) = &kept {
        wish.cover = Some(Cover {
            path: file.path(),
            picture: *picture,
            bytes: &[],
        });
    }
    let bytes;
    if let (Some(cover), Container::Ogg) = (&mut wish.cover, wish.out) {
        bytes = fs::read(cover.path).map_err(|error| MediaError::input(cover.path, &error))?;
        cover.bytes = &bytes;
    }

    let (args, text) = plan::work(&wish, &job.sources, &seen, &tracks, scratch.path());
    let measure = Measure::of(&job, &seen);
    let feed = text.map_or_else(|| job.feed.clone(), Feed::Text);
    let blame = |log: &Log| job.damaged(log, &tracks);
    let log = run.work(&args, feed, measure, &out.path, &blame)?;
    drop(kept);

    if log.cut_short() || log.says("Output file is empty") {
        let reason = if log.cut_short() {
            "it is cut short"
        } else {
            "there is nothing in it"
        };
        return Err(match job.sources.as_slice() {
            [only] => MediaError::unreadable(&only.path, reason),
            _ => MediaError::backend(NAME, log.message()),
        });
    }
    if fs::metadata(scratch.path()).map_err(failed)?.len() == 0 {
        return Err(MediaError::backend(NAME, "it wrote nothing"));
    }
    if !control.stopper.commit() {
        return Err(MediaError::Cancelled);
    }
    scratch.move_to(&out.path).map_err(failed)?;
    Ok(MediaOutput::of(out, plan::described(&tracks)))
}

/// An operation with its inputs checked.
struct Job<'a> {
    sources: Vec<Source>,
    feed: Feed,
    /// How many bytes the feed is, when it is files.
    fed: u64,
    convert: Option<allmedia_media::AudioTarget>,
    tags: Option<&'a Tags>,
    cover: Option<Cover<'a>>,
}

impl<'a> Job<'a> {
    fn read(op: &'a MediaOp, control: &Control) -> Result<Self, MediaError> {
        let mut job = Self {
            sources: Vec::new(),
            feed: Feed::Nothing,
            fed: 0,
            convert: None,
            tags: None,
            cover: None,
        };
        let stopped = || control.stopper.is_stopped();
        let media = |input: &Input| media(input, &stopped);
        match op {
            MediaOp::Merge {
                video,
                audio,
                subtitles,
                ..
            } => {
                job.sources.push(media(video)?);
                for input in audio {
                    job.sources.push(media(input)?);
                }
                for subtitle in subtitles {
                    let format = subtitle.format.unwrap_or(SubtitleFormat::Srt);
                    check::subtitles(&subtitle.path, format)?;
                    job.sources.push(Source {
                        path: subtitle.path.clone(),
                        kind: Reader::Subtitles(match format {
                            SubtitleFormat::WebVtt => "webvtt",
                            SubtitleFormat::Ass => "ass",
                            _ => "srt",
                        }),
                        piped: false,
                        said: vec![subtitle.stream()],
                        hidden: false,
                    });
                }
            }
            MediaOp::Remux { input, .. } => job.sources.push(media(input)?),
            MediaOp::JoinSegments {
                init,
                segments,
                streams,
                ..
            } => {
                let pieces: Vec<PathBuf> = init.iter().chain(segments).cloned().collect();
                let Some(first) = pieces.first().cloned() else {
                    return Err(MediaError::backend(NAME, "there are no pieces to join"));
                };
                let (kind, all) = check::pieces(&pieces, container(streams), &stopped)?;
                job.fed = all;
                job.feed = Feed::Files(pieces);
                job.sources.push(Source {
                    path: first,
                    kind: Reader::Media(kind),
                    piped: true,
                    said: streams.clone(),
                    hidden: false,
                });
            }
            MediaOp::ExtractAudio { input, convert, .. } => {
                job.convert = *convert;
                job.sources.push(media(input)?);
            }
            MediaOp::Tag {
                input, tags, cover, ..
            } => {
                job.sources.push(media(input)?);
                job.tags = Some(tags);
                if let Some(path) = cover {
                    let picture = check::cover(path)?;
                    if op.out().container == Container::Ogg && !fits_ogg(path) {
                        return Err(MediaError::unreadable(
                            path,
                            "it is too large for a cover in an Ogg file",
                        ));
                    }
                    job.cover = Some(Cover {
                        path,
                        picture,
                        bytes: &[],
                    });
                }
            }
        }
        Ok(job)
    }

    /// The input that ffmpeg found damaged on the way, when it did and it is
    /// known which one that is.
    fn damaged(&self, log: &Log, tracks: &[Track]) -> Option<&Path> {
        if !log.damaged() {
            return None;
        }
        if let Feed::Files(pieces) = &self.feed {
            // They were one input to ffmpeg.
            let [only] = pieces.as_slice() else {
                return None;
            };
            return Some(only);
        }
        if let [only] = self.sources.as_slice() {
            return Some(&only.path);
        }
        if let Some(track) = log.damaged_stream().and_then(|n| tracks.get(n)) {
            return self.sources.get(track.input()).map(|it| it.path.as_path());
        }
        let mut named = self.sources.iter().filter(|it| log.names(&it.path));
        match (named.next(), named.next()) {
            (Some(only), None) => Some(&only.path),
            // None, or one whose name another one's begins with.
            _ => None,
        }
    }
}

fn media(input: &Input, stopped: &dyn Fn() -> bool) -> Result<Source, MediaError> {
    let kind = check::media(&input.path, container(&input.streams), stopped)?;
    Ok(Source {
        path: input.path.clone(),
        kind: Reader::Media(kind),
        piped: false,
        said: input.streams.clone(),
        hidden: false,
    })
}

/// The container a file's streams are said to be in.
fn container(streams: &[StreamDesc]) -> Option<Container> {
    streams.iter().find_map(|stream| stream.container)
}

/// What progress is measured by. One operation keeps to one measure.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Measure {
    /// Bytes of pieces handed over, out of so many.
    Fed(u64),
    /// Seconds of media written, out of so many.
    Time(f64),
    /// Bytes written, when nothing says how many there will be.
    Written,
}

impl Measure {
    fn of(job: &Job<'_>, seen: &[Seen]) -> Self {
        match job.feed {
            Feed::Files(_) => Self::Fed(job.fed),
            _ => plan::duration(&job.sources, seen).map_or(Self::Written, Self::Time),
        }
    }

    /// Reads a line of ffmpeg's own progress.
    fn read(self, line: &str, control: &Control) {
        let Some((key, value)) = line.trim().split_once('=') else {
            return;
        };
        match (self, key) {
            (Self::Time(all), "out_time_us") => {
                if let Ok(micros) = value.trim().parse::<f64>() {
                    control.fraction(micros / 1e6 / all);
                }
            }
            (Self::Written, "total_size") => {
                if let Ok(bytes) = value.trim().parse() {
                    control.bytes(bytes);
                }
            }
            _ => {}
        }
    }
}

/// What a run said, line by line, with each name in one line whatever is in
/// the name.
#[derive(Debug, Default)]
struct Heard {
    names: Names,
    look: Look,
    log: Log,
}

impl Heard {
    fn of(args: &[OsString]) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            names: Names::of(args),
            ..Self::default()
        }))
    }

    fn listener(heard: &Arc<Mutex<Self>>) -> Box<dyn FnMut(&str) + Send> {
        let heard = Arc::clone(heard);
        Box::new(move |line| {
            let mut heard = heard.lock().unwrap_or_else(PoisonError::into_inner);
            let Self { names, look, log } = &mut *heard;
            names.push(line, |line| {
                look.push(line);
                log.push(line);
            });
        })
    }

    /// Everything, once the run is over.
    fn all(heard: &Mutex<Self>) -> (Look, Log) {
        let mut heard = heard.lock().unwrap_or_else(PoisonError::into_inner);
        let Self {
            mut names,
            mut look,
            mut log,
        } = std::mem::take(&mut *heard);
        names.finish(|line| {
            look.push(line);
            log.push(line);
        });
        (look, log)
    }
}

/// Runs of the program for one operation.
struct Run<'a> {
    tool: &'a Tool,
    control: &'a Arc<Control>,
}

impl Run<'_> {
    /// What the inputs hold, as ffmpeg sees them.
    fn look(&self, job: &Job<'_>) -> Result<Vec<Seen>, MediaError> {
        let args = plan::look(&job.sources);
        let heard = Heard::of(&args);
        let ended = self.run(
            &args,
            job.feed.clone(),
            Listeners {
                stdout: Box::new(|_| {}),
                stderr: Heard::listener(&heard),
                fed: Box::new(|_| {}),
            },
        )?;
        let (look, log) = Heard::all(&heard);
        let (status, fed) = ended;
        if let Fed::Failed(path, error) = fed {
            return Err(MediaError::input(path, &error));
        }
        let seen = look.finish();
        // It says "no output" when all went well, and that is an error to it
        // as well, so its exit status means nothing here.
        match job.sources.get(seen.len()) {
            None => Ok(seen),
            Some(source) if log.blames_an_input() => Err(MediaError::unreadable(
                &source.path,
                match log.reason() {
                    // One of the kinds it was not to look for.
                    Some(reason) if reason.starts_with("Format not on whitelist") => {
                        "it is of a kind that is not known here".into()
                    }
                    // It says "End of file" of a file with nothing it knows.
                    Some(reason) if reason != "End of file" => reason,
                    _ => "ffmpeg can't read it".into(),
                },
            )),
            Some(_) => Err(MediaError::backend(NAME, account(&log, status))),
        }
    }

    /// The work itself. Returns what ffmpeg had to say about it. `damaged`
    /// tells from that which input stopped it.
    fn work<'a>(
        &self,
        args: &[OsString],
        feed: Feed,
        measure: Measure,
        out: &Path,
        damaged: &dyn Fn(&Log) -> Option<&'a Path>,
    ) -> Result<Log, MediaError> {
        let heard = Heard::of(args);
        let (told, fed) = (Arc::clone(self.control), Arc::clone(self.control));
        let (status, fed) = self.run(
            args,
            feed,
            Listeners {
                stdout: Box::new(move |line| measure.read(line, &told)),
                stderr: Heard::listener(&heard),
                fed: Box::new(move |bytes| {
                    if let Measure::Fed(all) = measure {
                        #[allow(clippy::cast_precision_loss)]
                        fed.fraction(bytes as f64 / all.max(1) as f64);
                    }
                }),
            },
        )?;
        let (_, log) = Heard::all(&heard);
        if let Fed::Failed(path, error) = fed {
            return Err(MediaError::input(path, &error));
        }
        if !status.success() {
            return Err(match (no_room(&log), damaged(&log)) {
                (Some(kind), _) => MediaError::io(out, kind.into()),
                (None, Some(input)) => MediaError::unreadable(input, "it is damaged"),
                (None, None) => MediaError::backend(NAME, account(&log, status)),
            });
        }
        if matches!(fed, Fed::Unread) {
            return Err(MediaError::backend(
                NAME,
                format!("it stopped before the end of its input\n{}", log.message()),
            ));
        }
        Ok(log)
    }

    /// A cover that is in the file already, for the containers ffmpeg does
    /// not carry it over in. Matroska holds it as an attached file, and
    /// copied like the other streams it would turn into a second video. Ogg
    /// holds it as a tag, which ffmpeg takes out of the tags when it reads
    /// one.
    fn kept_cover(
        &self,
        wish: &Wish<'_>,
        job: &Job<'_>,
        seen: &[Seen],
        out: &Path,
    ) -> Result<Option<(Scratch, check::Picture)>, MediaError> {
        if !matches!(wish.kind, OpKind::Tag | OpKind::Remux)
            || !matches!(wish.out, Container::Mkv | Container::Ogg)
            || wish.cover.is_some()
        {
            return Ok(None);
        }
        let Some((stream, picture)) = seen.first().and_then(plan::picture) else {
            return Ok(None);
        };
        let scratch = Scratch::beside(out).map_err(|error| MediaError::io(out, error))?;
        let args = plan::picture_out(&job.sources[0], stream, scratch.path());
        let blame = |log: &Log| job.damaged(log, &[]);
        self.work(&args, Feed::Nothing, Measure::Fed(0), out, &blame)?;
        if wish.out == Container::Ogg && !fits_ogg(scratch.path()) {
            return Ok(None);
        }
        Ok(Some((scratch, picture)))
    }

    fn run(
        &self,
        args: &[OsString],
        feed: Feed,
        listeners: Listeners,
    ) -> Result<(ExitStatus, Fed), MediaError> {
        let program = &self.tool.program;
        let stopper = &self.control.stopper;
        match process::run(program, args, feed, listeners, stopper, None) {
            Ok(Ended::Exited(status, fed)) => Ok((status, fed)),
            Ok(Ended::Stopped | Ended::TimedOut) => Err(MediaError::Cancelled),
            Err(error) => Err(MediaError::backend(
                NAME,
                format!("can't run {}: {error}", program.display()),
            )),
        }
    }
}

/// Whether a picture is small enough for Ogg.
fn fits_ogg(picture: &Path) -> bool {
    fs::metadata(picture).is_ok_and(|about| about.len() <= comment::LARGEST_COVER)
}

/// ffmpeg's account of a failure, and how it ended when that adds anything.
fn account(log: &Log, status: ExitStatus) -> String {
    let message = log.message();
    if message.is_empty() {
        return format!("it ended with {status} and said nothing");
    }
    message
}

/// The file system's reason for a failure, when it was that.
fn no_room(log: &Log) -> Option<io::ErrorKind> {
    [
        ("No space left on device", io::ErrorKind::StorageFull),
        ("not enough space on the disk", io::ErrorKind::StorageFull),
        ("Disk quota exceeded", io::ErrorKind::QuotaExceeded),
        ("Read-only file system", io::ErrorKind::ReadOnlyFilesystem),
        ("File too large", io::ErrorKind::FileTooLarge),
    ]
    .into_iter()
    .find(|(words, _)| log.says(words))
    .map(|(_, kind)| kind)
}
