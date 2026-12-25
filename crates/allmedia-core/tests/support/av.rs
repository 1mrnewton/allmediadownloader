//! Real video and sound for the tests that have them put together: small
//! files, the formats a site offers them as, and a look into the result.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use allmedia_core::MediaRouter;
use allmedia_extract::{
    Url,
    types::{Format, FormatKind, Protocol},
};
use allmedia_media::{
    AudioCodec, BoxFuture, CancelToken, Container, MediaBackend, MediaError, MediaOp, MediaOutput,
    OpSpec, ProgressSink, StreamDesc, Support,
};
use allmedia_media_cutlass::CutlassBackend;
use allmedia_testkit::Server;
use cutlass_isobmff::{
    CodecId, Demux, IsoBmff, IsoBmffMux, MediaKind, Mux, MuxOptions, Packet, SampleFormat,
    SliceSource, StreamParams, Timescale,
};

use super::mp4;

/// One of the small files the Cutlass backend is tested with.
pub(crate) fn fixture(name: &str) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../allmedia-media-cutlass/tests");
    std::fs::read(folder.join("fixtures").join(name)).unwrap()
}

/// Sound that is MP3, in an MP4 file. Cutlass does not copy it.
pub(crate) fn mp3_in_mp4() -> Vec<u8> {
    let mut file = std::io::Cursor::new(Vec::new());
    let mut mux = IsoBmffMux::new(&mut file, MuxOptions::default());
    let rate = Timescale(44_100);
    let (depth, format) = (16, SampleFormat::Unknown);
    let mut track = StreamParams::audio(CodecId::Mp3, rate, 44_100, 2, depth, format);
    // Without any settings it would not say that it is MP3.
    track.extradata = vec![0];
    let track_id = mux.add_stream(&track).unwrap();
    for frame in 0..4 {
        mux.write_packet(&Packet {
            track_id,
            payload: vec![0xff, 0xfb, 0x90, 0x00],
            dts: frame * 1152,
            pts: frame * 1152,
            duration: 1152,
            timescale: rate,
            keyframe: true,
        })
        .unwrap();
    }
    mux.finish().unwrap();
    file.into_inner()
}

/// The same MP4 file made `len` bytes long with an empty box at its end,
/// for a download that takes a while.
pub(crate) fn padded(mut file: Vec<u8>, len: usize) -> Vec<u8> {
    let size = u32::try_from(len - file.len()).unwrap();
    file.extend(size.to_be_bytes());
    file.extend(b"free");
    file.resize(len, 0);
    file
}

/// A video without sound, `height` pixels high.
pub(crate) fn h264(id: &str, height: u32, url: Url) -> Format {
    Format {
        kind: FormatKind::VideoOnly,
        vcodec: Some("avc1.64000a".into()),
        ..mp4(id, height, url)
    }
}

/// Sound alone.
pub(crate) fn aac(id: &str, url: Url) -> Format {
    Format {
        kind: FormatKind::AudioOnly,
        ext: "m4a".into(),
        acodec: Some("mp4a.40.2".into()),
        width: None,
        height: None,
        ..mp4(id, 0, url)
    }
}

/// An HLS stream with video and sound.
pub(crate) fn hls(id: &str, height: u32, url: Url) -> Format {
    Format {
        protocol: Protocol::Hls,
        vcodec: Some("avc1.64000a".into()),
        acodec: Some("mp4a.40.2".into()),
        ..mp4(id, height, url)
    }
}

/// The pieces of [`playlist`], by the names it has for them.
pub(crate) const PIECES: [&str; 4] = ["init.mp4", "seg0.m4s", "seg1.m4s", "seg2.m4s"];

/// The playlist of a stream of fMP4 segments. `head` is put in front of the
/// segments, and `query` behind each link.
pub(crate) fn playlist(head: &str, query: &str) -> String {
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n#EXT-X-PLAYLIST-TYPE:VOD\n\
         {head}#EXT-X-MAP:URI=\"init.mp4{query}\"\n"
    );
    for piece in &PIECES[1..] {
        text += &format!("#EXTINF:0.4,\n{piece}{query}\n");
    }
    text + "#EXT-X-ENDLIST\n"
}

/// Serves the stream's playlist at `<folder>index.m3u8<query>` and its
/// pieces beside it.
pub(crate) fn serve_stream(server: &Server, folder: &str, query: &str) -> Url {
    for piece in PIECES {
        let body = fixture(&format!("segments/{piece}"));
        server.add_body(&format!("{folder}{piece}{query}"), body, "\"piece\"");
    }
    let path = format!("{folder}index.m3u8{query}");
    server.add_body(&path, playlist("", query).into_bytes(), "\"list\"");
    server.url_for(&path)
}

/// How many samples each stream of an MP4 file has: those of the video
/// streams, and those of the sound streams. Every sample is read, as a
/// player would.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Movie {
    pub(crate) video: Vec<usize>,
    pub(crate) sound: Vec<usize>,
}

pub(crate) fn movie(bytes: &[u8]) -> Movie {
    let mut source = SliceSource::new(bytes);
    let mut file = IsoBmff::open(&mut source).unwrap();
    let mut tracks: Vec<_> = file
        .streams()
        .iter()
        .map(|stream| (stream.params.track_id, stream.params.kind, 0))
        .collect();
    while let Some(packet) = file.read_packet(&mut source).unwrap() {
        assert!(!packet.payload.is_empty());
        for (id, _, samples) in &mut tracks {
            *samples += usize::from(*id == packet.track_id);
        }
    }
    let of = |wanted: fn(&MediaKind) -> bool| {
        let wanted = tracks.iter().filter(|(_, kind, _)| wanted(kind));
        wanted.map(|(_, _, samples)| *samples).collect()
    };
    Movie {
        video: of(|kind| matches!(kind, MediaKind::Video(_))),
        sound: of(|kind| matches!(kind, MediaKind::Audio(_))),
    }
}

/// What joining `h264.mp4` and `aac.m4a` must give.
pub(crate) fn joined() -> Movie {
    Movie {
        video: movie(&fixture("h264.mp4")).video,
        sound: movie(&fixture("aac.m4a")).sound,
    }
}

/// What making one file of the stream must give.
pub(crate) fn streamed() -> Movie {
    movie(
        &PIECES
            .map(|piece| fixture(&format!("segments/{piece}")))
            .concat(),
    )
}

/// The names of everything in a folder.
pub(crate) fn files_in(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// How an operation fails, given the first file it reads.
pub(crate) type Trouble = fn(&Path) -> MediaError;

/// Cutlass, held up: while the gate is shut an operation begins, writes
/// something beside the result and waits, until the gate opens or it is
/// cancelled.
#[derive(Clone, Default)]
pub(crate) struct Gate {
    shut: Arc<AtomicBool>,
    waiting: Arc<AtomicUsize>,
    /// How the next operation fails, if it is to fail.
    trouble: Arc<Mutex<Option<Trouble>>>,
}

impl Gate {
    pub(crate) fn shut() -> Self {
        let gate = Self::default();
        gate.shut.store(true, Ordering::SeqCst);
        gate
    }

    pub(crate) fn open(&self) {
        self.shut.store(false, Ordering::SeqCst);
    }

    /// How many operations have begun while it was shut.
    pub(crate) fn begun(&self) -> usize {
        self.waiting.load(Ordering::SeqCst)
    }

    /// The next operation fails like this.
    pub(crate) fn fail_once(&self, how: Trouble) {
        *self.trouble.lock().unwrap() = Some(how);
    }

    pub(crate) fn router(&self) -> MediaRouter {
        MediaRouter::new(vec![Arc::new(self.clone())])
    }
}

/// Deleted when the operation is over, as a backend must.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl MediaBackend for Gate {
    fn name(&self) -> &'static str {
        "cutlass"
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        CutlassBackend::new().supports(spec)
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async move {
            if self.shut.load(Ordering::SeqCst) {
                let out = &op.out().path;
                let name = out.file_name().unwrap().to_str().unwrap();
                let scratch = Scratch(out.with_file_name(format!(".{name}.7-1.part")));
                std::fs::write(&scratch.0, b"half").unwrap();
                self.waiting.fetch_add(1, Ordering::SeqCst);
                while self.shut.load(Ordering::SeqCst) {
                    if cancel.is_cancelled() {
                        return Err(MediaError::Cancelled);
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
            if let Some(how) = self.trouble.lock().unwrap().take() {
                return Err(how(op.input_paths()[0]));
            }
            CutlassBackend::new().run(op, progress, cancel).await
        })
    }
}

/// Stands in for ffmpeg: takes everything, lays its inputs end to end, and
/// remembers what it was asked to do.
#[derive(Clone, Default)]
pub(crate) struct Tape(Arc<Mutex<Vec<String>>>, Option<AudioCodec>);

impl Tape {
    pub(crate) fn done(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    /// One that finds sound alone in every file, in this codec.
    pub(crate) fn finds_only(codec: AudioCodec) -> Self {
        Self(Arc::default(), Some(codec))
    }

    /// Cutlass first, then this, as in the app.
    pub(crate) fn behind_cutlass(&self) -> MediaRouter {
        MediaRouter::new(vec![
            Arc::new(CutlassBackend::new()),
            Arc::new(self.clone()),
        ])
    }
}

impl MediaBackend for Tape {
    fn name(&self) -> &'static str {
        "ffmpeg"
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        let aac = StreamDesc::audio(AudioCodec::Aac).codec;
        match spec.out {
            Container::M4a if spec.inputs.iter().any(|s| s.codec != aac) => {
                Support::no("M4A files hold AAC")
            }
            _ => Support::Yes,
        }
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        _: &'a dyn ProgressSink,
        _: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(op.spec().to_string());
            if let Some(codec) = self.1 {
                let found = StreamDesc::audio(codec);
                if op.spec().inputs.iter().any(|s| s.codec != found.codec) {
                    let path = op.input_paths()[0];
                    return Err(MediaError::unfit(path, "it is something else", vec![found]));
                }
            }
            let read = |path: &&Path| std::fs::read(path).unwrap();
            let whole: Vec<u8> = op.input_paths().iter().flat_map(read).collect();
            std::fs::write(&op.out().path, whole).unwrap();
            Ok(MediaOutput::of(op.out(), op.spec().inputs))
        })
    }
}
