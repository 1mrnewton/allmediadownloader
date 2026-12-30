//! A server with a video, a sound and a stream on it, a media backend that
//! lays files end to end, and folders under `target/`.

// Each test file uses a part of this module.
#![allow(
    dead_code,
    unreachable_pub,
    missing_debug_implementations,
    clippy::unwrap_used
)]

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use allmedia_assemble::{
    Assembler, Assembly, AssemblyControl, Finish, Outcome, Part, Phase, Progress, ResumeRecord,
};
use allmedia_engine::{Engine, UrlSource};
use allmedia_media::{
    AudioCodec, BoxFuture, CancelToken, Container, MediaBackend, MediaError, MediaOp, MediaOutput,
    MediaRouter, OpKind, OpSpec, ProgressSink, StreamDesc, Support, VideoCodec,
};
use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_stream::StreamRequest;
use allmedia_testkit::{Page, PageServer, Server, ServerConfig, serve, serve_pages_logged};
use serde_json::Value;

/// Lays its inputs end to end, each with its length before it, under a line
/// that says what was done. So a result shows every byte that went in, and
/// in which order.
#[derive(Default)]
pub struct Tape {
    /// Stop half-way through a merge, the last operation, and wait for the
    /// cancel. Its temporary file is beside the destination then.
    pub hang: AtomicBool,
    /// The media has no sound in it, whatever is said about it.
    pub silent: AtomicBool,
    /// Operations that are waiting like that.
    pub hanging: AtomicUsize,
    /// Every operation that was started, in words.
    pub log: Mutex<Vec<String>>,
}

impl Tape {
    /// What an operation makes of these inputs.
    pub fn of(kind: &str, container: Container, inputs: &[&[u8]]) -> Vec<u8> {
        let mut out = format!("{kind} into {container}\n").into_bytes();
        for input in inputs {
            out.extend_from_slice(format!("[{}]", input.len()).as_bytes());
            out.extend_from_slice(input);
        }
        out
    }

    pub fn done(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

/// Removes the temporary file unless it was renamed, also when the future is
/// dropped.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl MediaBackend for Tape {
    fn name(&self) -> &'static str {
        "tape"
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        match spec.out {
            Container::Ogg => Support::no("Can't write Ogg"),
            _ => Support::Yes,
        }
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async move {
            let spec = op.spec().to_string();
            let wants_sound = spec.contains("AAC");
            self.log.lock().unwrap().push(spec);
            if wants_sound && self.silent.load(Ordering::SeqCst) {
                let path = op.input_paths().first().unwrap().to_path_buf();
                return Err(MediaError::unfit(
                    path,
                    "it has no audio track",
                    vec![h264()],
                ));
            }
            let out = op.out().clone();
            let mut inputs = Vec::new();
            for path in op.input_paths() {
                inputs.push(fs::read(path).map_err(|error| MediaError::input(path, &error))?);
            }
            let inputs: Vec<&[u8]> = inputs.iter().map(Vec::as_slice).collect();
            let whole = Self::of(&op.kind().to_string(), out.container, &inputs);

            let name = out.path.file_name().unwrap().to_str().unwrap();
            let temporary = Temporary(out.path.with_file_name(format!(".{name}.7-1.part")));
            let failed = |error| MediaError::io(&out.path, error);
            let mut file = fs::File::create(&temporary.0).map_err(failed)?;
            let (first, second) = whole.split_at(whole.len() / 2);
            file.write_all(first).map_err(failed)?;
            progress.report(allmedia_media::Progress::fraction(0.5));
            if self.hang.load(Ordering::SeqCst) && op.kind() == OpKind::Merge {
                self.hanging.fetch_add(1, Ordering::SeqCst);
                cancel.cancelled().await;
            }
            if cancel.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            file.write_all(second).map_err(failed)?;
            drop(file);
            fs::rename(&temporary.0, &out.path).map_err(failed)?;
            Ok(MediaOutput::of(&out, op.spec().inputs))
        })
    }
}

/// How many segments the stream has.
pub const SEGMENTS: usize = 12;

/// Where the pieces of the stream are on the server: the init piece, then
/// the segments. All have different lengths.
fn piece_path(index: usize) -> String {
    match index {
        0 => "/hls/init.mp4".into(),
        _ => segment_path(index - 1),
    }
}

pub fn segment_path(index: usize) -> String {
    format!("/hls/seg-{index}.m4s")
}

/// Everything a test needs.
pub struct World {
    /// The video at `/file.bin`, the sound at `/sound.m4a`, the pieces.
    pub server: Server,
    /// The playlist. Any path it does not know is a 404.
    pub pages: PageServer,
    pub sound: Arc<Vec<u8>>,
    /// The init piece, then the segments.
    pub pieces: Vec<Arc<Vec<u8>>>,
    pub tape: Arc<Tape>,
    pub net: Net,
    pub engine: Engine,
    pub assembler: Assembler,
    home: PathBuf,
}

impl World {
    /// A world with a video of `video` bytes, and `delay` after every 16 KiB
    /// the server sends.
    pub async fn new(name: &str, video: usize, delay: Duration) -> Self {
        Self::with_playlist(name, video, delay, |base| playlist(base, SEGMENTS)).await
    }

    pub async fn with_playlist(
        name: &str,
        video: usize,
        delay: Duration,
        playlist: impl Fn(&str) -> String,
    ) -> Self {
        let server = serve(ServerConfig {
            chunk_delay: delay,
            ..ServerConfig::new(video)
        })
        .await;
        let sound = server.add_file("/sound.m4a", 300_000, "\"sound\"");
        let pieces = (0..=SEGMENTS)
            .map(|index| {
                let length = if index == 0 {
                    900
                } else {
                    60_000 + index * 777
                };
                server.add_file(&piece_path(index), length, &format!("\"p{index}\""))
            })
            .collect();
        let pages = serve_pages_logged(vec![Page::new(
            "/v/index.m3u8",
            "application/vnd.apple.mpegurl",
            playlist(&server.base),
        )])
        .await;

        let home = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/allmedia-assemble-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(home.join("done")).unwrap();

        let tape = Arc::new(Tape::default());
        let (net, engine, assembler) = tools(&tape);
        Self {
            server,
            pages,
            sound,
            pieces,
            tape,
            net,
            engine,
            assembler,
            home,
        }
    }

    /// Throws the client, the engine and the assembler away and makes new
    /// ones, as a restart of the app does.
    pub fn restart(&mut self) {
        (self.net, self.engine, self.assembler) = tools(&self.tape);
    }

    pub fn dest(&self) -> PathBuf {
        self.home.join("done/clip.mp4")
    }

    pub fn work(&self) -> PathBuf {
        self.home.join("work/job-1")
    }

    /// The video file.
    pub fn video(&self) -> Part {
        let source = Arc::new(UrlSource::new(self.server.url()));
        Part::file(source, vec![h264()])
    }

    /// The sound file.
    pub fn sound(&self) -> Part {
        let link = self.server.url_for("/sound.m4a");
        Part::file(Arc::new(UrlSource::new(link)), vec![aac()])
    }

    /// A file that is not there.
    pub fn missing(&self) -> Part {
        let link = Url::parse(&format!("{}/gone.m4a?sig=s3cr3t", self.pages.base)).unwrap();
        Part::file(Arc::new(UrlSource::new(link)), vec![aac()])
    }

    pub fn request(&self) -> StreamRequest {
        let link = Url::parse(&format!("{}/v/index.m3u8", self.pages.base)).unwrap();
        StreamRequest::new(link).identity("job 1, format hls-720")
    }

    /// The stream, holding this.
    pub fn stream(&self, holds: StreamDesc) -> Part {
        Part::stream(Arc::new(self.assembler.hls(self.request())), vec![holds])
    }

    pub fn merge(&self, parts: Vec<Part>) -> Assembly {
        let container = Container::Mp4;
        self.tune(Assembly::new(
            parts,
            Finish::Merge { container },
            self.dest(),
            self.work(),
        ))
    }

    /// Small pieces and few connections, so there is something to see.
    pub fn tune(&self, mut assembly: Assembly) -> Assembly {
        assembly.options.files.connections = 3;
        assembly.options.files.min_split = 64 * 1024;
        assembly.options.files.write_buffer = 32 * 1024;
        assembly.options.files.max_retries = 1;
        assembly.options.files.retry_delay = Duration::from_millis(20);
        assembly.options.files.sync_every = Duration::from_millis(10);
        assembly.options.streams.parallel = 2;
        assembly.options.streams.piece_retries = 1;
        assembly.options.streams.retry_delay = Duration::from_millis(20);
        assembly
    }

    /// The stream as the backend joins it.
    pub fn joined(&self, container: Container) -> Vec<u8> {
        let pieces: Vec<&[u8]> = self.pieces.iter().map(|piece| piece.as_slice()).collect();
        Tape::of("join segments", container, &pieces)
    }

    /// Every path that was asked for, on both servers, in no order.
    pub fn requests(&self) -> Vec<String> {
        let files = self.server.state.request_log.lock().unwrap();
        let pages = self.pages.request_log.lock().unwrap();
        files
            .iter()
            .chain(pages.iter())
            .map(|request| request.path.clone())
            .collect()
    }

    /// Forgets the requests so far.
    pub fn forget(&self) {
        self.server.state.request_log.lock().unwrap().clear();
        self.pages.request_log.lock().unwrap().clear();
    }

    /// The names in the folder of the result.
    pub fn results(&self) -> Vec<String> {
        names(&self.home.join("done"))
    }

    /// The end of a test that passed: nothing may be left but the result.
    pub fn clean_up(self) {
        assert!(!self.work().exists(), "the work folder is gone");
        fs::remove_dir_all(&self.home).unwrap();
    }
}

fn tools(tape: &Arc<Tape>) -> (Net, Engine, Assembler) {
    let net = Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        // A server that says nothing says nothing for good.
        read_timeout: Duration::from_secs(3600),
        ..NetConfig::default()
    })
    .unwrap();
    let engine = Engine::new(net.clone());
    let router = MediaRouter::new(vec![tape.clone()]);
    let assembler = Assembler::new(engine.clone(), net.clone(), Arc::new(router));
    (net, engine, assembler)
}

/// A playlist of `count` segments on the server at `base`.
pub fn playlist(base: &str, count: usize) -> String {
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n\
         #EXT-X-MAP:URI=\"{base}/hls/init.mp4\"\n"
    );
    for index in 0..count {
        text.push_str(&format!("#EXTINF:4.0,\n{base}{}\n", segment_path(index)));
    }
    text.push_str("#EXT-X-ENDLIST\n");
    text
}

pub fn h264() -> StreamDesc {
    StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4)
}

pub fn aac() -> StreamDesc {
    StreamDesc::audio(AudioCodec::Aac).in_container(Container::M4a)
}

/// A server without ranges that breaks off: see [`breaks_off`].
pub struct BreaksOff {
    pub link: Url,
    pub body: Vec<u8>,
    /// How often the file was asked for, but for the question what it is.
    pub downloads: Arc<AtomicUsize>,
    /// Has the first download break off. It waits for that after half of the
    /// file, unless this is `None`.
    break_now: Option<mpsc::Sender<()>>,
}

/// Serves one file, whole each time it is asked for. The first `times`
/// downloads end after half of it.
pub fn breaks_off(times: usize) -> BreaksOff {
    serve_half(times, None)
}

/// The same for one download, which ends when
/// [`until_waiting`](BreaksOff::until_waiting) says so.
pub fn breaks_off_when_told() -> BreaksOff {
    let (tell, told) = mpsc::channel();
    BreaksOff {
        break_now: Some(tell),
        ..serve_half(1, Some(told))
    }
}

fn serve_half(times: usize, told: Option<mpsc::Receiver<()>>) -> BreaksOff {
    let body = allmedia_testkit::body(100_000);
    let downloads = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let link = format!("http://{}/v.mp4?sig=s3cr3t", listener.local_addr().unwrap());
    let (served, count) = (body.clone(), Arc::clone(&downloads));
    // Ends with the test's process.
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut asked = Vec::new();
            let mut some = [0; 4096];
            while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
                match socket.read(&mut some) {
                    Ok(length) if length > 0 => asked.extend_from_slice(&some[..length]),
                    _ => break,
                }
            }
            let asked = String::from_utf8_lossy(&asked).to_lowercase();
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                served.len()
            );
            let _ = socket.write_all(head.as_bytes());
            if asked.contains("\r\nrange:") {
                continue;
            }
            let breaks = count.fetch_add(1, Ordering::SeqCst) < times;
            let length = if breaks {
                served.len() / 2
            } else {
                served.len()
            };
            let _ = socket.write_all(&served[..length]);
            if let Some(told) = told.as_ref().filter(|_| breaks) {
                let _ = told.recv();
            }
        }
    });
    BreaksOff {
        link: Url::parse(&link).unwrap(),
        body,
        downloads,
        break_now: None,
    }
}

impl BreaksOff {
    /// This file as the video.
    pub fn video(&self) -> Part {
        Part::file(Arc::new(UrlSource::new(self.link.clone())), vec![h264()])
    }

    /// Has the download break off, and waits until the wait before the next
    /// one begins: a file without ranges starts over, so what was there
    /// counts no more. For [`breaks_off_when_told`].
    pub async fn until_waiting(&self, control: &AssemblyControl) {
        until(control, |now| now.downloaded > 0).await;
        self.break_now.as_ref().unwrap().send(()).unwrap();
        until(control, |now| (now.downloaded, now.connections) == (0, 0)).await;
        assert_eq!(self.downloads.load(Ordering::SeqCst), 1);
    }
}

/// The names in a folder, sorted. None for a folder that is not there.
pub fn names(folder: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// How long a test waits for what is sure to come, on a machine that is as
/// busy as can be. What a pause must not wait for takes an hour in these
/// tests, or has no end.
pub const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// Waits until the progress is as wanted.
pub async fn until(control: &AssemblyControl, wanted: impl Fn(&Progress) -> bool) -> Progress {
    let begun = Instant::now();
    while begun.elapsed() < LONGEST_WAIT {
        let now = control.progress();
        if wanted(&now) {
            return now;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("it never came to that: {:?}", control.progress());
}

/// What the record has under `saved` for a part.
pub fn saved(record: &ResumeRecord, part: usize) -> Value {
    serde_json::to_value(record).unwrap()["parts"][part]["saved"].clone()
}

/// The bytes of a file part that are there, by the record.
pub fn file_bytes(record: &ResumeRecord, part: usize) -> u64 {
    let saved = saved(record, part);
    let segments = saved["file"]["segments"].as_array();
    let bytes = |segment: &Value| segment["downloaded"].as_u64().unwrap();
    segments.map_or(0, |segments| segments.iter().map(bytes).sum())
}

/// The pieces of a stream part that are there, by the record.
pub fn stream_pieces(record: &ResumeRecord, part: usize) -> usize {
    saved(record, part)["stream"]["pieces"]
        .as_u64()
        .unwrap_or(0) as usize
}

/// Waits until the record is as wanted.
pub async fn until_record(control: &AssemblyControl, wanted: impl Fn(&ResumeRecord) -> bool) {
    until(control, |_| wanted(&control.resume_record())).await;
}

/// Has the server send some of the video file and no more, so that it stays
/// incomplete however slow the machine is, and waits until that is there.
pub async fn hold_video(world: &World, control: &AssemblyControl, part: usize) {
    // More than the answer to the question what the file is.
    let is_sent = || world.server.state.bytes_served_on("/file.bin") > 1;
    until(control, |_| is_sent()).await;
    let forever = Duration::from_secs(3600);
    world.server.set_chunk_delay("/file.bin", forever);
    until_record(control, |record| file_bytes(record, part) > 0).await;
}

/// Waits until the media backend hangs in the finish.
pub async fn until_hanging(world: &World, control: &AssemblyControl) {
    let before = world.tape.hanging.load(Ordering::SeqCst);
    until(control, |now| {
        now.phase == Phase::Finishing && world.tape.hanging.load(Ordering::SeqCst) > before
    })
    .await;
}

/// The finished file, checked against what the outcome says.
pub fn result(outcome: Outcome) -> Vec<u8> {
    match outcome {
        Outcome::Completed { path, bytes } => {
            let file = fs::read(path).unwrap();
            assert_eq!(file.len() as u64, bytes);
            file
        }
        Outcome::Paused(_) => panic!("it was paused"),
    }
}
