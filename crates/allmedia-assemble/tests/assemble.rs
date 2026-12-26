//! Assemblies that run from the start to the end.

mod support;

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_assemble::{
    AssembleError, Assembler, Assembly, Finish, Outcome, Part, Phase, StreamFetch, discard,
};
use allmedia_media::{
    AudioCodec, BoxFuture as Boxed, CancelToken, Container, MediaBackend, MediaError, MediaOp,
    MediaOutput, MediaRouter, OpSpec, ProgressSink, StreamDesc, Support, VideoCodec,
};
use allmedia_stream::{BoxFuture, FetchOptions, Fetched, StreamError};
use support::*;

const MP4: Container = Container::Mp4;

#[tokio::test]
async fn two_files_are_merged() {
    let world = World::new("two-files", 700_000, Duration::from_millis(2)).await;
    let assembly = world.merge(vec![world.video(), world.sound()]);
    let handle = world.assembler.start(assembly, None);
    let control = handle.control();

    // As one download: one size, and one row of ranges that covers it.
    let now = until(&control, |now| now.ranges.is_some() && now.downloaded > 0).await;
    assert_eq!((now.total, now.estimated), (Some(1_000_000), false));
    let ranges = now.ranges.expect("both are files");
    let mut next = 0;
    for range in &ranges {
        assert_eq!(range.segment.start, next);
        next = range.segment.end + 1;
    }
    assert_eq!(next, 1_000_000);

    let made = result(handle.wait().await.expect("finished"));
    let wanted = Tape::of("merge", MP4, &[&world.server.body, &world.sound]);
    assert!(made == wanted, "the bytes are the ones served, in order");
    assert_eq!(
        world.tape.done(),
        ["merge H.264 (MP4) + AAC (M4A) into MP4"]
    );
    let now = control.progress();
    assert_eq!((now.phase, now.finished), (Phase::Finishing, Some(1.0)));
    assert_eq!((now.downloaded, now.connections), (1_000_000, 0));
    assert_eq!(world.results(), ["clip.mp4"]);
    world.clean_up();
}

#[tokio::test]
async fn a_stream_and_a_file_are_merged() {
    let world = World::new("stream-and-file", 10, Duration::from_millis(1)).await;
    let assembly = world.merge(vec![world.stream(h264()), world.sound()]);
    let handle = world.assembler.start(assembly, None);
    let control = handle.control();

    let now = until(&control, |now| now.total.is_some()).await;
    assert!(now.ranges.is_none(), "a stream has none");

    let made = result(handle.wait().await.expect("finished"));
    let wanted = Tape::of("merge", MP4, &[&world.joined(MP4), &world.sound]);
    assert!(made == wanted, "the bytes are the ones served, in order");
    let all: usize = world.pieces.iter().map(|piece| piece.len()).sum();
    let now = control.progress();
    assert_eq!(now.total, Some((all + world.sound.len()) as u64));
    assert!(!now.estimated);
    assert_eq!(world.results(), ["clip.mp4"]);
    world.clean_up();
}

#[tokio::test]
async fn a_single_stream_is_joined_straight_into_the_result() {
    let world = World::new("one-stream", 10, Duration::ZERO).await;
    let finish = Finish::Remux { container: MP4 };
    let parts = vec![world.stream(h264())];
    let assembly = world.tune(Assembly::new(parts, finish, world.dest(), world.work()));
    let handle = world.assembler.start(assembly, None);
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == world.joined(MP4));
    assert_eq!(world.tape.done(), ["join segments of H.264 (MP4) into MP4"]);
    world.clean_up();
}

#[tokio::test]
async fn a_guess_about_what_a_part_holds_is_put_right() {
    let world = World::new("guess", 10, Duration::ZERO).await;
    world.tape.silent.store(true, Ordering::SeqCst);
    let assembly = |guessed| {
        let mut part = world.stream(h264());
        let Part::Stream { input, .. } = &mut part else {
            unreachable!()
        };
        input.push(aac());
        let finish = Finish::Remux { container: MP4 };
        let mut assembly = world.tune(Assembly::new(
            vec![part],
            finish,
            world.dest(),
            world.work(),
        ));
        assembly.options.guessed = guessed;
        assembly
    };

    // Said for certain, the sound that is not there is an error.
    let handle = world.assembler.start(assembly(false), None);
    let saved = handle.control();
    let error = handle.wait().await.expect_err("there is no sound");
    assert!(error.to_string().contains("no audio track"), "{error}");
    assert!(world.results().is_empty());

    // As a guess, the picture is taken alone, and nothing is asked for again.
    world.forget();
    let handle = world
        .assembler
        .start(assembly(true), Some(saved.resume_record()));
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == world.joined(MP4));
    let done = world.tape.done();
    assert_eq!(
        done.last().unwrap(),
        "join segments of H.264 (MP4) into MP4"
    );
    assert!(!world.requests().iter().any(|path| path.ends_with(".m4s")));
    world.clean_up();
}

/// A backend that takes some operations and finds something else in every
/// file than what was said. Its work, if it takes any, is the tape's.
struct Picky {
    name: &'static str,
    takes: fn(&OpSpec) -> bool,
    finds: Option<StreamDesc>,
    tape: Arc<Tape>,
}

impl MediaBackend for Picky {
    fn name(&self) -> &'static str {
        self.name
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        match (self.takes)(spec) {
            true => Support::Yes,
            false => Support::no("not this"),
        }
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> Boxed<'a, Result<MediaOutput, MediaError>> {
        if let Some(finds) = &self.finds {
            let said = format!("{}: {}", self.name, op.spec());
            self.tape.log.lock().expect("the log").push(said);
            let path = op.input_paths()[0].to_path_buf();
            let error = MediaError::unfit(path, self.name, vec![finds.clone()]);
            return Box::pin(async { Err(error) });
        }
        self.tape.run(op, progress, cancel)
    }
}

#[tokio::test]
async fn a_part_that_is_something_else_goes_to_the_backend_that_takes_it() {
    let world = World::new("something-else", 1000, Duration::ZERO).await;
    let hevc = || StreamDesc::video(VideoCodec::Hevc).in_container(MP4);
    let picky = |name, takes, finds| {
        let tape = Arc::clone(&world.tape);
        let backend = Picky {
            name,
            takes,
            finds,
            tape,
        };
        Arc::new(backend) as Arc<dyn MediaBackend>
    };
    let start = |router| {
        let (engine, net) = (world.engine.clone(), world.net.clone());
        let assembler = Assembler::new(engine, net, Arc::new(router));
        let assembly = world.merge(vec![world.video(), world.sound()]);
        assembler.start(assembly, None).wait()
    };
    let is_h264 = |spec: &OpSpec| spec.to_string().contains("H.264");

    // The first knows better what it is, and leaves it to the second.
    let first = picky("first", is_h264, Some(hevc()));
    let second = picky("second", |spec| spec.to_string().contains("HEVC"), None);
    let router = MediaRouter::new(vec![first.clone(), second.clone()]);
    result(start(router).await.expect("finished"));
    assert_eq!(
        world.tape.done(),
        [
            "first: merge H.264 (MP4) + AAC (M4A) into MP4",
            "merge HEVC (MP4) + AAC (M4A) into MP4"
        ]
    );
    fs::remove_file(world.dest()).unwrap();

    // It is what was said, and the first can't do it all the same.
    world.tape.log.lock().unwrap().clear();
    let stuck = picky("stuck", |_| true, Some(h264()));
    let router = MediaRouter::new(vec![stuck.clone(), picky("last", |_| true, None)]);
    result(start(router).await.expect("finished"));
    assert_eq!(world.tape.done().len(), 2);
    fs::remove_file(world.dest()).unwrap();

    // Nobody is left, or nobody else may be asked. The first says why.
    let last = picky("last", |_| true, Some(h264()));
    let limited = vec![stuck.clone(), picky("other", |_| true, None)];
    for router in [
        MediaRouter::new(vec![stuck, last]),
        MediaRouter::new(limited).with_override("stuck"),
    ] {
        let error = start(router).await.expect_err("nobody takes it");
        assert_eq!(error.to_string(), "the video can't be used: stuck");
        assert_eq!(error.part().map(|part| part.index), Some(0));
        assert!(world.work().exists(), "the parts are kept");
        discard(&world.work()).await.unwrap();
    }
    world.clean_up();
}

/// A backend that knows what is in every file, and leaves out what a
/// container can't hold.
struct Knowing {
    holds: Vec<StreamDesc>,
    can_write: fn(&StreamDesc, Container) -> bool,
    tape: Arc<Tape>,
}

impl MediaBackend for Knowing {
    fn name(&self) -> &'static str {
        "knowing"
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        let can = |stream| (self.can_write)(stream, spec.out);
        match spec.inputs.iter().all(|s| s.codec.is_known() && can(s)) {
            true => Support::Yes,
            false => Support::no("not this"),
        }
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> Boxed<'a, Result<MediaOutput, MediaError>> {
        let spec = op.spec();
        let there = |said: &StreamDesc| self.holds.iter().any(|held| held.codec == said.codec);
        if !spec.inputs.iter().all(there) {
            let path = op.input_paths()[0].to_path_buf();
            let error = MediaError::unfit(path, "it is not what was said", self.holds.clone());
            return Box::pin(async { Err(error) });
        }
        let kept = self.holds.iter().filter(|s| (self.can_write)(s, spec.out));
        let streams = kept.cloned().collect();
        Box::pin(async move {
            let made = self.tape.run(op, progress, cancel).await?;
            Ok(MediaOutput::new(made.path, made.container, streams))
        })
    }
}

#[tokio::test]
async fn the_container_follows_what_the_parts_hold() {
    const M4A: Container = Container::M4a;
    const MP3: Container = Container::Mp3;
    let world = World::new("other-container", 10, Duration::ZERO).await;
    let backend = Knowing {
        holds: vec![StreamDesc::audio(AudioCodec::Mp3)],
        can_write: |stream, out| match out {
            Container::M4a => stream.codec == aac().codec,
            Container::Mp3 => stream.codec == StreamDesc::audio(AudioCodec::Mp3).codec,
            _ => false,
        },
        tape: Arc::clone(&world.tape),
    };
    let (engine, net) = (world.engine.clone(), world.net.clone());
    let router = MediaRouter::new(vec![Arc::new(backend)]);
    let assembler = Assembler::new(engine, net, Arc::new(router));
    let assembly = |others: &[Container]| {
        let finish = Finish::Remux { container: M4A };
        let dest = world.dest().with_file_name("Song no. 5.m4a");
        let parts = vec![world.stream(aac())];
        let mut assembly = world.tune(Assembly::new(parts, finish, dest, world.work()));
        assembly.options.other_containers = others.to_vec();
        assembly.options.keep_note = true;
        assembly
    };

    // Not without having been told.
    let handle = assembler.start(assembly(&[]), None);
    let saved = handle.resume_record();
    handle.wait().await.expect_err("M4A can't hold it");
    assert!(world.results().is_empty());

    // The name is taken, and stays with the file that has it.
    // Leave to replace the one that was named is none for this one.
    let others = [M4A, MP3];
    let song = world.dest().with_file_name("Song no. 5.mp3");
    fs::write(&song, "another").unwrap();
    for overwrite in [false, true] {
        let mut assembly = assembly(&others);
        assembly.options.overwrite = overwrite;
        let error = assembler.start(assembly, Some(saved.clone())).wait().await;
        let Err(AssembleError::DestinationExists { path }) = error else {
            panic!("{error:?}");
        };
        assert_eq!(path, song);
        assert_eq!(fs::read(&song).unwrap(), b"another");
    }
    fs::remove_file(&song).unwrap();

    let handle = assembler.start(assembly(&others), None);
    let control = handle.control();
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == world.joined(MP3));
    assert_eq!(world.results(), ["Song no. 5.mp3"]);

    // The app is cut off before it has stored that, and starts it again.
    let done = world.tape.done().len();
    for record in [Some(control.resume_record()), None] {
        let again = assembler.start(assembly(&others), record).wait().await;
        let Outcome::Completed { path, .. } = again.expect("finished") else {
            panic!("it was paused");
        };
        assert_eq!(path, song);
    }
    assert_eq!(world.tape.done().len(), done, "nothing is made again");
    discard(&world.work()).await.unwrap();
    world.clean_up();
}

#[tokio::test]
async fn sound_without_a_name_is_never_lost_on_the_way() {
    const MKV: Container = Container::Mkv;
    let world = World::new("nameless", 10, Duration::ZERO).await;
    let start = |can_write| {
        let backend = Knowing {
            holds: vec![h264(), StreamDesc::audio(None)],
            can_write,
            tape: Arc::clone(&world.tape),
        };
        let (engine, net) = (world.engine.clone(), world.net.clone());
        let router = MediaRouter::new(vec![Arc::new(backend)]);
        let assembler = Assembler::new(engine, net, Arc::new(router));
        let mut part = world.stream(h264());
        let Part::Stream { input, .. } = &mut part else {
            unreachable!()
        };
        input.push(aac());
        let finish = Finish::Remux { container: MP4 };
        let mut assembly = Assembly::new(vec![part], finish, world.dest(), world.work());
        assembly.options.guessed = true;
        assembly.options.other_containers = vec![MKV];
        assembler.start(assembly, None).wait()
    };

    let made = result(start(|_, _| true).await.expect("finished"));
    assert!(made == world.joined(MP4));
    fs::remove_file(world.dest()).unwrap();
    // This one has no room for it, and the next has.
    let made = result(
        start(|s, out| s.codec.is_known() || out == MKV)
            .await
            .expect("finished"),
    );
    assert!(made == world.joined(MKV));
    assert_eq!(world.results(), ["clip.mkv"]);
    fs::remove_file(world.dest().with_extension("mkv")).unwrap();

    let error = start(|s, _| s.codec.is_known()).await.expect_err("lost");
    assert!(error.to_string().contains("not what was said"), "{error}");
    assert!(world.results().is_empty(), "{:?}", world.results());
    discard(&world.work()).await.unwrap();
    world.clean_up();
}

/// A backend that calls every input damaged, or fails in another way.
struct Strict {
    name: &'static str,
    says: fn(PathBuf) -> MediaError,
}

impl MediaBackend for Strict {
    fn name(&self) -> &'static str {
        self.name
    }

    fn supports(&self, _: &OpSpec) -> Support {
        Support::Yes
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        _: &'a dyn ProgressSink,
        _: CancelToken,
    ) -> Boxed<'a, Result<MediaOutput, MediaError>> {
        let error = (self.says)(op.input_paths()[0].to_path_buf());
        Box::pin(async { Err(error) })
    }
}

#[tokio::test]
async fn a_part_is_damaged_when_the_last_backend_says_so() {
    let world = World::new("strict", 1000, Duration::ZERO).await;
    let strict = |name, says| Arc::new(Strict { name, says }) as Arc<dyn MediaBackend>;
    let damaged = |name| strict(name, |path| MediaError::unreadable(path, "damaged"));
    let unfit = |name| strict(name, |path| MediaError::unfit(path, "unfit", vec![]));
    let start = |router| {
        let (engine, net) = (world.engine.clone(), world.net.clone());
        let assembler = Assembler::new(engine, net, Arc::new(router));
        let assembly = world.merge(vec![world.video(), world.sound()]);
        assembler.start(assembly, None).wait()
    };

    // Another one is less strict.
    let tape = Arc::clone(&world.tape) as Arc<dyn MediaBackend>;
    let router = MediaRouter::new(vec![damaged("first"), tape.clone()]);
    result(start(router).await.expect("finished"));
    fs::remove_file(world.dest()).unwrap();

    // What the last one says decides whether the part is worth keeping.
    let cases = [
        (vec![damaged("one"), damaged("two")], true),
        (vec![unfit("one"), damaged("two")], true),
        (vec![damaged("one"), unfit("two")], false),
    ];
    let limited = MediaRouter::new(vec![damaged("one"), tape]).with_override("one");
    let routers = cases.map(|(backends, is_damaged)| (MediaRouter::new(backends), is_damaged));
    for (router, is_damaged) in routers.into_iter().chain([(limited, true)]) {
        let error = start(router).await.expect_err("nobody takes it");
        assert_eq!(error.part().map(|part| part.index), Some(0));
        let AssembleError::Finish { cause, .. } = error else {
            panic!("{error:?}");
        };
        let says_so = matches!(*cause, MediaError::InputUnreadable { .. });
        assert_eq!(says_so, is_damaged, "{cause}");
        discard(&world.work()).await.unwrap();
    }
    world.clean_up();
}

#[tokio::test]
async fn an_operation_nobody_can_do_is_refused_before_any_request() {
    let world = World::new("refused", 1000, Duration::ZERO).await;
    let mut assembly = world.merge(vec![world.video(), world.stream(aac())]);
    assert!(world.assembler.check(&assembly).is_ok());
    assembly.finish = Finish::Merge {
        container: Container::Ogg,
    };
    let refused = world.assembler.check(&assembly).expect_err("refused");
    assert_eq!(refused.refusals[0].reason, "Can't write Ogg");

    // Starting it all the same does nothing either.
    let ended = world.assembler.start(assembly, None).wait().await;
    assert!(matches!(ended, Err(AssembleError::Unsupported(_))));
    assert_eq!(world.requests(), Vec::<String>::new());
    world.clean_up();
}

#[tokio::test]
async fn a_file_at_the_destination_is_not_overwritten() {
    let world = World::new("taken", 400_000, Duration::from_millis(5)).await;
    let assembly = || world.merge(vec![world.video(), world.sound()]);
    fs::write(world.dest(), "mine").expect("write");

    // Seen at once: nothing is downloaded.
    let ended = world.assembler.start(assembly(), None).wait().await;
    assert!(matches!(
        ended,
        Err(AssembleError::DestinationExists { .. })
    ));
    assert_eq!(world.requests(), Vec::<String>::new());
    assert!(!world.work().exists());

    // It appears while the parts are on their way.
    fs::remove_file(world.dest()).expect("removed");
    let handle = world.assembler.start(assembly(), None);
    let control = handle.control();
    until(&control, |now| now.downloaded > 0).await;
    fs::write(world.dest(), "mine").expect("write");
    let ended = handle.wait().await;
    assert!(matches!(
        ended,
        Err(AssembleError::DestinationExists { .. })
    ));
    assert_eq!(fs::read(world.dest()).expect("read"), b"mine");
    assert_eq!(world.results(), ["clip.mp4"], "and nothing beside it");

    // Under another name it is finished from the parts that are there.
    world.forget();
    let mut renamed = assembly();
    renamed.dest = world.dest().with_file_name("clip (1).mp4");
    let handle = world
        .assembler
        .start(renamed, Some(control.resume_record()));
    let made = result(handle.wait().await.expect("finished"));
    assert_eq!(world.requests(), Vec::<String>::new());
    assert_eq!(fs::read(world.dest()).expect("read"), b"mine");

    // And with the caller's word it is replaced.
    let mut replacing = assembly();
    replacing.options.overwrite = true;
    let handle = world.assembler.start(replacing, None);
    assert!(result(handle.wait().await.expect("finished")) == made);
    assert!(fs::read(world.dest()).expect("read") == made);
    world.clean_up();
}

#[tokio::test]
async fn a_file_of_the_same_size_does_not_pass_for_the_result() {
    let world = World::new("same-size", 400_000, Duration::from_millis(5)).await;
    let assembly = || world.merge(vec![world.video(), world.sound()]);
    let made = Tape::of("merge", MP4, &[&world.server.body, &world.sound]);
    let zeros = vec![0; made.len()];

    let handle = world.assembler.start(assembly(), None);
    let control = handle.control();
    until(&control, |now| now.downloaded > 0).await;
    fs::write(world.dest(), &zeros).expect("write");
    let ended = handle.wait().await;
    assert!(matches!(
        ended,
        Err(AssembleError::DestinationExists { .. })
    ));

    // Again: it is still somebody else's, and the parts are kept.
    world.forget();
    let record = control.resume_record();
    let ended = world.assembler.start(assembly(), Some(record.clone()));
    assert!(matches!(
        ended.wait().await,
        Err(AssembleError::DestinationExists { .. })
    ));
    assert!(fs::read(world.dest()).expect("read") == zeros);

    // With the caller's word it is replaced, and not taken for the result.
    let mut replacing = assembly();
    replacing.options.overwrite = true;
    let handle = world.assembler.start(replacing, Some(record));
    assert!(result(handle.wait().await.expect("finished")) == made);
    assert_eq!(world.requests(), Vec::<String>::new());
    assert_eq!(world.results(), ["clip.mp4"]);
    world.clean_up();
}

#[tokio::test]
async fn an_expired_stream_carries_on_with_a_fresh_link() {
    let world = World::new("fresh-link", 10, Duration::ZERO).await;
    // The server knows no such path and answers 403.
    let mut old = world.request();
    old.url = world.server.url_for("/old/index.m3u8");
    let fresh = world.request();

    let stale = Arc::new(world.assembler.hls(old.clone()));
    let merge = |stream| world.merge(vec![Part::stream(stream, vec![h264()]), world.sound()]);
    let ended = world.assembler.start(merge(stale), None).wait().await;
    let error = ended.expect_err("expired");
    assert!(error.is_expired(), "{error}");

    let again = world.assembler.hls(old).refresh_with(move || {
        let fresh = fresh.clone();
        Box::pin(async move { Ok(fresh) })
    });
    let handle = world.assembler.start(merge(Arc::new(again)), None);
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == Tape::of("merge", MP4, &[&world.joined(MP4), &world.sound]));
    world.clean_up();
}

/// A stream whose folder somebody else holds when the fetch begins.
#[derive(Debug)]
struct Held {
    stream: Arc<dyn StreamFetch>,
    lock: Arc<Mutex<Option<fs::File>>>,
    fetches: Arc<AtomicUsize>,
}

impl StreamFetch for Held {
    fn fetch<'a>(
        &'a self,
        folder: &'a std::path::Path,
        options: FetchOptions,
    ) -> BoxFuture<'a, Result<Fetched, StreamError>> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        fs::create_dir_all(folder).expect("a folder");
        let file = fs::File::create(folder.join("stream.lock")).expect("a lock file");
        file.lock().expect("locked");
        *self.lock.lock().expect("no panic") = Some(file);
        self.stream.fetch(folder, options)
    }
}

/// The fetch waits for its folder by itself, and nobody waits a second time
/// after that.
#[tokio::test]
async fn a_folder_that_is_held_is_waited_for_once() {
    let world = World::new("held", 10, Duration::ZERO).await;
    for (wait, freed) in [(Duration::ZERO, false), (Duration::from_secs(3600), true)] {
        let (lock, fetches) = (Arc::default(), Arc::default());
        let held = Held {
            stream: Arc::new(world.assembler.hls(world.request())),
            lock: Arc::clone(&lock),
            fetches: Arc::clone(&fetches),
        };
        let mut assembly = world.merge(vec![Part::stream(Arc::new(held), vec![h264()])]);
        assembly.options.streams.folder_wait = wait;
        world.forget();
        let handle = world.assembler.start(assembly, None);
        if freed {
            while !world.requests().iter().any(|path| path.contains(".m3u8")) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            lock.lock().expect("no panic").take();
            assert!(result(handle.wait().await.expect("finished")) == world.joined(MP4));
        } else {
            let error = handle.wait().await.expect_err("busy");
            assert!(error.to_string().contains("another download"), "{error}");
            discard(&world.work()).await.expect("removed");
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }
    world.clean_up();
}

#[tokio::test]
async fn a_file_and_a_stream_share_the_speed_limit() {
    const LIMIT: u64 = 400_000;
    let world = World::new("limit", 8_000_000, Duration::ZERO).await;
    world.engine.global_limit().set_rate(LIMIT);
    let assembly = world.merge(vec![world.video(), world.stream(aac())]);
    let started = std::time::Instant::now();
    let handle = world.assembler.start(assembly, None);
    // Until the stream has come some way, however long the disk took to get
    // it going. Had it to wait for the file, that would be complete by then.
    until_record(&handle.control(), |record| stream_pieces(record, 1) >= 5).await;
    handle.pause();
    let Ok(Outcome::Paused(record)) = handle.wait().await else {
        panic!("it was paused");
    };
    let seconds = started.elapsed().as_secs_f64();

    let stream = saved(&record, 1)["stream"]["bytes"].as_u64();
    let stream = stream.expect("the stream's progress");
    let file = file_bytes(&record, 0);
    assert!(file > LIMIT / 4, "the file got {file}");
    assert!(file < 8_000_000, "the file did not go first");
    assert!(stream > LIMIT / 4, "the stream got {stream}");
    // A burst, and what the connections held when they were stopped.
    let most = LIMIT as f64 * seconds * 1.5 + 300_000.0;
    let all = file + stream;
    assert!((all as f64) < most, "{all} bytes in {seconds} s");
    discard(&world.work()).await.expect("removed");
    world.clean_up();
}
