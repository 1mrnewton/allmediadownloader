//! Pausing, being dropped, and carrying on.

mod support;

use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_assemble::{AssembleError, AssemblyHandle, Outcome, Part, ResumeRecord, discard};
use allmedia_engine::{BoxFuture, EngineError, Source, SourceRequest, UrlSource};
use allmedia_media::Container;
use allmedia_net::Url;
use serde_json::Value;
use support::*;

const MP4: Container = Container::Mp4;

/// Stores the record and reads it again, as the app does.
fn stored(record: &ResumeRecord) -> ResumeRecord {
    let text = serde_json::to_string(record).expect("json");
    serde_json::from_str(&text).expect("a record")
}

fn paused(outcome: Outcome) -> ResumeRecord {
    match outcome {
        Outcome::Paused(record) => record,
        Outcome::Completed { .. } => panic!("it was finished"),
    }
}

#[tokio::test]
async fn after_a_pause_only_what_is_missing_is_asked_for() {
    let mut world = World::new("pause", 1_200_000, Duration::from_millis(40)).await;
    let slow = Duration::from_millis(150);
    world.server.set_chunk_delay("/file.bin", slow);
    let assembly = world.merge(vec![world.video(), world.stream(aac())]);
    let handle = world.assembler.start(assembly, None);
    let control = handle.control();
    hold_video(&world, &control, 0).await;
    until_record(&control, |record| stream_pieces(record, 1) >= SEGMENTS / 2).await;
    control.pause();
    let record = stored(&paused(handle.wait().await.expect("paused")));
    let now = control.progress();
    assert_eq!(now.connections, 0);
    assert_eq!(record.downloaded(), now.downloaded);
    drop(control);

    // What was there when it stood still.
    let json = serde_json::to_value(&record).expect("json");
    let ranges: Vec<(u64, u64)> = json["parts"][0]["saved"]["file"]["segments"]
        .as_array()
        .expect("segments")
        .iter()
        .map(|segment| {
            let number = |name: &str| segment[name].as_u64().expect("a number");
            (number("start"), number("start") + number("downloaded"))
        })
        .filter(|(start, end)| start < end)
        .collect();
    assert!(!ranges.is_empty());
    let segments: Vec<usize> = names(&world.work().join("part-1"))
        .iter()
        .filter_map(|name| {
            name.strip_prefix("seg-")?
                .strip_suffix(".m4s")?
                .parse()
                .ok()
        })
        .collect();
    assert!(!segments.is_empty() && segments.len() < SEGMENTS);

    // Everything is new but the record and the folder.
    world.restart();
    world.forget();
    world.server.set_chunk_delay("/file.bin", Duration::ZERO);
    let assembly = world.merge(vec![world.video(), world.stream(aac())]);
    let handle = world.assembler.start(assembly, Some(record));
    let made = result(handle.wait().await.expect("finished"));
    let joined = world.joined(Container::M4a);
    let wanted = Tape::of("merge", MP4, &[&world.server.body, &joined]);
    assert!(made == wanted, "the same bytes as without a pause");

    let asked = world.requests();
    for index in segments {
        assert!(!asked.contains(&segment_path(index)), "segment {index}");
    }
    assert!(!asked.contains(&"/hls/init.mp4".to_owned()));
    for request in world.server.state.requests_to("/file.bin") {
        let range = request.header("range").expect("a range");
        let range = range.strip_prefix("bytes=").expect("bytes");
        // The question what the file is.
        if range == "0-0" {
            continue;
        }
        let first: u64 = range
            .split('-')
            .next()
            .unwrap_or("")
            .parse()
            .expect("a number");
        let there = ranges
            .iter()
            .any(|(start, end)| (*start..*end).contains(&first));
        assert!(!there, "{range} was there already: {ranges:?}");
    }
    let served = world.server.state.requests_to("/file.bin");
    assert!(served.len() > 1, "the rest of the file was asked for");
    world.clean_up();
}

/// Runs an assembly up to a finish that hangs.
async fn hanging(world: &World) -> AssemblyHandle {
    world.tape.hang.store(true, Ordering::SeqCst);
    let assembly = world.merge(vec![world.stream(h264()), world.sound()]);
    let handle = world.assembler.start(assembly, None);
    until_hanging(world, &handle.control()).await;
    handle
}

/// Starts again and expects the result without a single request.
async fn finishes_from_the_parts(world: World, record: ResumeRecord) {
    world.forget();
    world.tape.hang.store(false, Ordering::SeqCst);
    let assembly = world.merge(vec![world.stream(h264()), world.sound()]);
    let handle = world.assembler.start(assembly, Some(record));
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == Tape::of("merge", MP4, &[&world.joined(MP4), &world.sound]));
    assert_eq!(world.requests(), Vec::<String>::new());
    assert_eq!(world.results(), ["clip.mp4"]);
    world.clean_up();
}

#[tokio::test]
async fn a_finish_that_was_paused_is_done_again_from_the_parts() {
    let world = World::new("finish-paused", 10, Duration::ZERO).await;
    let handle = hanging(&world).await;
    let finished = handle.progress().finished.expect("the backend tells");
    assert!(finished > 0.5 && finished < 1.0, "in the second of two");
    assert_eq!(world.results().len(), 1, "the backend's temporary file");
    handle.pause();
    let record = stored(&paused(handle.wait().await.expect("paused")));
    assert_eq!(world.results(), Vec::<String>::new(), "nothing half-made");
    let kept = names(&world.work());
    assert!(kept.contains(&"part-0".into()) && kept.contains(&"part-1.media".into()));
    finishes_from_the_parts(world, record).await;
}

#[tokio::test]
async fn a_finish_whose_handle_was_dropped_is_done_again_from_the_parts() {
    let world = World::new("finish-dropped", 10, Duration::ZERO).await;
    let handle = hanging(&world).await;
    let control = handle.control();
    assert_eq!(world.results().len(), 1, "the backend's temporary file");
    drop(handle);
    // Nobody waits for it, so it is looked at until it is over.
    until(&control, |_| world.results().is_empty()).await;
    let kept = names(&world.work());
    assert!(kept.contains(&"part-0".into()) && kept.contains(&"part-1.media".into()));
    let record = stored(&control.resume_record());
    // The start waits until the one before has left the folder.
    finishes_from_the_parts(world, record).await;
}

#[tokio::test]
async fn a_dropped_download_stops_and_can_be_carried_on() {
    let world = World::new("dropped", 600_000, Duration::from_millis(8)).await;
    let assembly = || world.merge(vec![world.video(), world.stream(aac())]);
    let handle = world.assembler.start(assembly(), None);
    let control = handle.control();
    until(&control, |now| now.downloaded > 300_000).await;
    drop(handle);
    let handle = world
        .assembler
        .start(assembly(), Some(control.resume_record()));
    let made = result(handle.wait().await.expect("finished"));
    let joined = world.joined(Container::M4a);
    assert!(made == Tape::of("merge", MP4, &[&world.server.body, &joined]));
    world.clean_up();
}

#[tokio::test]
async fn a_result_that_was_placed_before_a_crash_is_not_made_again() {
    let world = World::new("placed", 10, Duration::ZERO).await;
    let handle = hanging(&world).await;
    // The note as it is while the finish writes: put what a crash right
    // after the last rename leaves in its place.
    let note = world.work().join("output.json");
    let text = fs::read(&note).expect("a note");
    handle.pause();
    let record = paused(handle.wait().await.expect("paused"));
    let mut value: Value = serde_json::from_slice(&text).expect("json");
    value["bytes"] = 9.into();
    fs::write(&note, value.to_string()).expect("write");
    fs::write(world.dest(), "the clip.").expect("write");

    world.forget();
    let before = world.tape.done();
    let assembly = world.merge(vec![world.stream(h264()), world.sound()]);
    let handle = world.assembler.start(assembly, Some(record));
    assert_eq!(result(handle.wait().await.expect("finished")), b"the clip.");
    assert_eq!(world.requests(), Vec::<String>::new());
    assert_eq!(world.tape.done(), before);
    world.clean_up();
}

#[tokio::test]
async fn a_result_is_known_until_its_folder_is_discarded() {
    let world = World::new("noted", 10, Duration::ZERO).await;
    let assembly = || {
        let mut assembly = world.merge(vec![world.stream(h264()), world.sound()]);
        assembly.options.keep_note = true;
        assembly
    };
    let handle = world.assembler.start(assembly(), None);
    let made = result(handle.wait().await.expect("finished"));
    let mut left: Vec<_> = fs::read_dir(world.work())
        .expect("the folder is there")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["assembly.lock", "output.json"], "the parts are gone");

    // The app was cut off, and all it knows is what it wanted.
    world.forget();
    let before = world.tape.done();
    let handle = world.assembler.start(assembly(), None);
    assert!(result(handle.wait().await.expect("finished")) == made);
    assert_eq!(world.requests(), Vec::<String>::new());
    assert_eq!(world.tape.done(), before);
    assert_eq!(world.results(), ["clip.mp4"]);

    // It is about this result. Other parts or another place make another.
    let other = world.merge(vec![world.sound()]);
    let ended = world.assembler.start(other, None).wait().await;
    assert!(matches!(
        ended,
        Err(AssembleError::DestinationExists { .. })
    ));

    discard(&world.work()).await.expect("discarded");
    assert_eq!(world.results(), ["clip.mp4"], "the result stays");
    let ended = world.assembler.start(assembly(), None).wait().await;
    assert!(matches!(
        ended,
        Err(AssembleError::DestinationExists { .. })
    ));
    world.clean_up();
}

#[tokio::test]
async fn a_record_of_another_version_starts_over() {
    let world = World::new("version", 200_000, Duration::from_millis(5)).await;
    let assembly = || world.merge(vec![world.video(), world.sound()]);
    let handle = world.assembler.start(assembly(), None);
    until(&handle.control(), |now| now.downloaded > 100_000).await;
    handle.pause();
    let record = paused(handle.wait().await.expect("paused"));
    let mut value = serde_json::to_value(&record).expect("json");
    value["version"] = 99.into();
    let record: ResumeRecord = serde_json::from_value(value).expect("no error");
    assert_eq!(record.downloaded(), 0);

    let handle = world.assembler.start(assembly(), Some(record));
    assert_eq!(handle.progress().downloaded, 0);
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == Tape::of("merge", MP4, &[&world.server.body, &world.sound]));
    world.clean_up();
}

/// Pauses, and expects the answer without a wait for what never comes.
async fn pauses_promptly(handle: AssemblyHandle) -> ResumeRecord {
    handle.pause();
    let ended = tokio::time::timeout(LONGEST_WAIT, handle.wait()).await;
    paused(ended.expect("promptly").expect("paused"))
}

/// A source that never answers after its first few requests, nor when it is
/// asked for a fresh link.
#[derive(Debug)]
struct Mute {
    source: UrlSource,
    answers: AtomicUsize,
    /// How often it was asked without an answer.
    unanswered: Arc<AtomicUsize>,
}

impl Mute {
    fn new(link: Url, answers: usize) -> (Self, Arc<AtomicUsize>) {
        let unanswered = Arc::new(AtomicUsize::new(0));
        let mute = Self {
            source: UrlSource::new(link),
            answers: answers.into(),
            unanswered: Arc::clone(&unanswered),
        };
        (mute, unanswered)
    }
}

impl Source for Mute {
    fn request(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        if self.answers.load(Ordering::SeqCst) == 0 {
            return self.refresh();
        }
        self.answers.fetch_sub(1, Ordering::SeqCst);
        self.source.request()
    }

    fn refresh(&self) -> BoxFuture<'_, Result<SourceRequest, EngineError>> {
        self.unanswered.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn a_pause_does_not_wait_for_the_source() {
    let world = World::new("mute", 600_000, Duration::from_millis(20)).await;
    // Asked for what to request: here, then by the engine.
    for answers in [0, 1] {
        let (mute, unanswered) = Mute::new(world.server.url(), answers);
        let video = Part::file(Arc::new(mute), vec![h264()]);
        let handle = world.assembler.start(world.merge(vec![video]), None);
        until(&handle.control(), |_| unanswered.load(Ordering::SeqCst) > 0).await;
        pauses_promptly(handle).await;
    }

    // Asked for a fresh link in the middle of the file.
    let (mute, unanswered) = Mute::new(world.server.url(), usize::MAX);
    let video = Part::file(Arc::new(mute), vec![h264()]);
    let handle = world.assembler.start(world.merge(vec![video]), None);
    until(&handle.control(), |now| now.downloaded > 0).await;
    *world.server.state.valid_path.lock().expect("a path") = "/moved.bin".into();
    until(&handle.control(), |_| unanswered.load(Ordering::SeqCst) > 0).await;
    let record = pauses_promptly(handle).await;
    assert!(file_bytes(&record, 0) > 0, "what was there is kept");

    discard(&world.work()).await.expect("removed");
    world.clean_up();
}

#[tokio::test]
async fn a_pause_does_not_wait_until_a_file_without_ranges_is_tried_again() {
    let world = World::new("wait", 10, Duration::ZERO).await;
    let server = breaks_off_when_told();
    let assembly = |wait| {
        let mut assembly = world.merge(vec![server.video()]);
        assembly.options.files.retry_delay = wait;
        assembly
    };
    let hour = Duration::from_secs(3600);
    let handle = world.assembler.start(assembly(hour), None);
    server.until_waiting(&handle.control()).await;
    let record = pauses_promptly(handle).await;
    assert_eq!(record.downloaded(), 0, "it starts from zero");

    let handle = world
        .assembler
        .start(assembly(Duration::ZERO), Some(record));
    let made = result(handle.wait().await.expect("finished"));
    assert!(made == Tape::of("remux", MP4, &[&server.body]));
    world.clean_up();
}

#[tokio::test]
async fn a_pause_does_not_wait_for_a_server_that_says_nothing() {
    let world = World::new("silent", 10, Duration::ZERO).await;
    // Takes the connection and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let link = format!("http://{}/v.mp4", silent.local_addr().expect("an address"));
    let source = UrlSource::new(Url::parse(&link).expect("a url"));
    let video = Part::file(Arc::new(source), vec![h264()]);
    let handle = world
        .assembler
        .start(world.merge(vec![video, world.sound()]), None);
    // The sound is complete, also on disk: a file's last sync is waited for,
    // and can take a while on a busy machine.
    until_record(&handle.control(), |record| {
        saved(record, 1)["complete"].is_object()
    })
    .await;
    pauses_promptly(handle).await;

    discard(&world.work()).await.expect("removed");
    world.clean_up();
}

/// In whatever moment of its beginning it is stopped, nothing of it turns up
/// once it has ended.
#[tokio::test(flavor = "multi_thread")]
async fn an_assembly_that_is_stopped_as_it_begins_leaves_no_folder() {
    let world = World::new("begun", 10, Duration::ZERO).await;
    let gate = world.server.hold("/s/index.m3u8", 0);
    for spins in 0..400 {
        let handle = (world.assembler).start(world.merge(vec![world.stream(h264())]), None);
        for _ in 0..spins * 10 {
            tokio::task::yield_now().await;
        }
        handle.pause();
        let Ok(Outcome::Paused(record)) = handle.wait().await else {
            panic!("it was paused");
        };
        assert_eq!(record.downloaded(), 0);
        assert!(!world.work().exists(), "{spins}");
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert!(!world.work().exists(), "{spins}, a moment later");
    }
    gate.open();
    world.clean_up();
}
