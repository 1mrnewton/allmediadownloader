//! Shared by the integration tests: a way to run a future to its end
//! without an async runtime, a folder to write in, the fixtures, and a way
//! to read a file back and say whether it holds what an input held.
//!
//! Files are read back with Cutlass's own reader, the one the backend reads
//! its inputs with. What that shares with the backend is the parsing; the
//! comparisons here are written apart from the backend's own arithmetic.

#![allow(dead_code)] // each test file uses its own part

pub(crate) mod ffmpeg;
pub(crate) mod memory;
pub(crate) mod ogg;
pub(crate) mod sound;
pub(crate) mod tags;
pub(crate) mod ts;
pub(crate) mod webm;

use std::{
    fs,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::{Duration, Instant},
};

use allmedia_media::{
    AudioCodec, CancelToken, Container, MediaBackend, MediaError, MediaOp, MediaOutput, NoProgress,
    StreamDesc, VideoCodec,
};
use allmedia_media_cutlass::CutlassBackend;
use cutlass_isobmff::{
    CodecId, Demux, Edit, IsoBmff, IsoBmffMux, MediaKind, Mux, MuxOptions, Packet, SliceSource,
    StreamParams,
};

/// How long a test may wait for anything before it is counted as hung.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

/// Wakes by unparking the thread that waits.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs a future to its end on this thread. Panics when it takes longer
/// than [`PATIENCE`], so a lost wake fails a test and does not hang it.
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the future did not finish in time");
        thread::park_timeout(left);
    }
}

/// Runs an operation on the backend, with no progress shown and no cancel.
pub(crate) fn run(op: MediaOp) -> Result<MediaOutput, MediaError> {
    block_on(CutlassBackend::new().run(op, &NoProgress, CancelToken::new()))
}

/// The same for work that may take longer than [`PATIENCE`] on a machine that
/// has other things to do. It counts as hung when it gets no further for that
/// long.
pub(crate) fn run_long(op: MediaOp) -> Result<MediaOutput, MediaError> {
    let moved = Mutex::new(Instant::now());
    let sink = |_| *moved.lock().expect("lock") = Instant::now();
    let backend = CutlassBackend::new();
    let mut run = pin!(backend.run(op, &sink, CancelToken::new()));
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(output) = run.as_mut().poll(&mut cx) {
            return output;
        }
        let still = moved.lock().expect("lock").elapsed();
        assert!(still < PATIENCE, "the run got no further");
        thread::park_timeout(PATIENCE - still);
    }
}

/// An empty folder under the build's own temporary folder, made new for
/// each call with the same name.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("allmedia-media-cutlass")
        .join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("clear the scratch folder");
    }
    fs::create_dir_all(&dir).expect("make the scratch folder");
    dir
}

/// The names of everything in a folder, in order.
pub(crate) fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read the folder")
        .map(|entry| {
            entry
                .expect("a folder entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// A fixture's path. `tests/fixtures/make.sh` says how each was made.
pub(crate) fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Copies a fixture into `dir` under its own file name.
pub(crate) fn place(name: &str, dir: &Path) -> io::Result<PathBuf> {
    let to = dir.join(Path::new(name).file_name().expect("a file name"));
    fs::copy(fixture(name), &to)?;
    Ok(to)
}

/// The pieces of the HLS fixture: the init piece, then the segments.
pub(crate) const INIT: &str = "segments/init.mp4";
pub(crate) const SEGMENTS: [&str; 3] = [
    "segments/seg0.m4s",
    "segments/seg1.m4s",
    "segments/seg2.m4s",
];

pub(crate) fn h264(container: Container) -> StreamDesc {
    StreamDesc::video(VideoCodec::H264).in_container(container)
}

pub(crate) fn aac(container: Container) -> StreamDesc {
    StreamDesc::audio(AudioCodec::Aac).in_container(container)
}

/// One sample as a file holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sample {
    pub(crate) payload: Vec<u8>,
    pub(crate) dts: i64,
    pub(crate) pts: i64,
    pub(crate) duration: u32,
    pub(crate) keyframe: bool,
}

/// One track read back from a file.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Track {
    pub(crate) codec: CodecId,
    pub(crate) entry: [u8; 4],
    pub(crate) kind: MediaKind,
    pub(crate) timescale: u32,
    /// The timescale of the movie the track was read from, which its edit
    /// durations are in.
    pub(crate) movie_timescale: u32,
    pub(crate) language: [u8; 3],
    pub(crate) extradata: Vec<u8>,
    pub(crate) edits: Vec<Edit>,
    pub(crate) samples: Vec<Sample>,
}

impl Track {
    pub(crate) fn is_video(&self) -> bool {
        matches!(self.kind, MediaKind::Video(_))
    }

    pub(crate) fn is_audio(&self) -> bool {
        matches!(self.kind, MediaKind::Audio(_))
    }

    /// How long the track is held back before it starts, in seconds: its
    /// empty edits.
    fn dwell(&self) -> f64 {
        let ticks: u64 = self
            .edits
            .iter()
            .take_while(|edit| edit.media_time.is_none())
            .map(|edit| edit.segment_duration)
            .sum();
        ticks as f64 / f64::from(self.movie_timescale)
    }

    /// The presentation time that plays first: the start of its media edit.
    fn media_start(&self) -> i64 {
        self.edits
            .iter()
            .find_map(|edit| edit.media_time)
            .unwrap_or(0)
    }

    /// What is decoded before the first of it is shown, in seconds.
    pub(crate) fn media_start_seconds(&self) -> f64 {
        self.media_start() as f64 / f64::from(self.timescale)
    }

    /// The moment each sample is shown, in seconds from the start of the
    /// file, in sample order. Negative for a sample the edit list cuts
    /// away at the start.
    pub(crate) fn shown(&self) -> Vec<f64> {
        let dwell = self.dwell();
        let start = self.media_start();
        self.samples
            .iter()
            .map(|sample| dwell + (sample.pts - start) as f64 / f64::from(self.timescale))
            .collect()
    }

    /// The moment the track stops playing, in seconds from the start of
    /// the file: where its edit list ends, or its last sample when the
    /// list leaves that open or runs past it.
    pub(crate) fn ends(&self) -> f64 {
        let start = self.media_start();
        let end = self
            .samples
            .iter()
            .map(|sample| sample.pts + i64::from(sample.duration))
            .max()
            .unwrap_or(start);
        let media = (end - start) as f64 / f64::from(self.timescale);
        let stated: u64 = self
            .edits
            .iter()
            .filter(|edit| edit.media_time.is_some())
            .map(|edit| edit.segment_duration)
            .sum();
        let stated = stated as f64 / f64::from(self.movie_timescale);
        self.dwell()
            + if stated > 0.0 {
                stated.min(media)
            } else {
                media
            }
    }

    /// All sample bytes together.
    pub(crate) fn bytes(&self) -> usize {
        self.samples.iter().map(|sample| sample.payload.len()).sum()
    }
}

/// A file read back.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Movie {
    pub(crate) brands: Vec<[u8; 4]>,
    pub(crate) movie_timescale: u32,
    pub(crate) tracks: Vec<Track>,
}

impl Movie {
    pub(crate) fn video(&self) -> &Track {
        self.tracks
            .iter()
            .find(|track| track.is_video())
            .expect("a video track")
    }

    pub(crate) fn audio(&self) -> &Track {
        self.tracks
            .iter()
            .find(|track| track.is_audio())
            .expect("an audio track")
    }

    /// The moment the file stops playing: its longest track's end.
    pub(crate) fn ends(&self) -> f64 {
        self.tracks.iter().map(Track::ends).fold(0.0, f64::max)
    }
}

/// Reads a file with Cutlass's reader: every track and every sample.
pub(crate) fn read(path: &Path) -> Result<Movie, String> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    read_bytes(&bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// Reads the pieces of a stream as the one file they were cut from.
pub(crate) fn read_pieces(paths: &[PathBuf]) -> Result<Movie, String> {
    let mut bytes = Vec::new();
    for path in paths {
        bytes.extend(fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?);
    }
    read_bytes(&bytes)
}

fn read_bytes(bytes: &[u8]) -> Result<Movie, String> {
    let mut source = SliceSource::new(bytes);
    let mut demux = IsoBmff::open(&mut source).map_err(|error| error.to_string())?;
    let movie_timescale = demux.movie_timescale().get();
    let mut tracks: Vec<(u32, Track)> = demux
        .streams()
        .iter()
        .map(|stream| {
            (
                stream.params.track_id,
                Track {
                    codec: stream.params.codec,
                    entry: stream.params.sample_entry,
                    kind: stream.params.kind,
                    timescale: stream.params.timescale.get(),
                    movie_timescale,
                    language: stream.params.language,
                    extradata: stream.params.extradata.clone(),
                    edits: stream.edits.clone(),
                    samples: Vec::new(),
                },
            )
        })
        .collect();
    while let Some(packet) = demux
        .read_packet(&mut source)
        .map_err(|error| error.to_string())?
    {
        let (_, track) = tracks
            .iter_mut()
            .find(|(id, _)| *id == packet.track_id)
            .ok_or("a sample of a track the file does not list")?;
        track.samples.push(Sample {
            payload: packet.payload,
            dts: packet.dts,
            pts: packet.pts,
            duration: packet.duration,
            keyframe: packet.keyframe,
        });
    }
    Ok(Movie {
        brands: demux.brands().to_vec(),
        movie_timescale,
        tracks: tracks.into_iter().map(|(_, track)| track).collect(),
    })
}

/// Writes `to` as a plain MP4 holding the one track of a fixture `times`
/// over, end to end: a larger input for the tests that need a run to take
/// a while. It is made with Cutlass's writer, so no program is needed.
pub(crate) fn grow(name: &str, times: u32, to: &Path) {
    let bytes = fs::read(fixture(name)).expect("read the fixture");
    let mut source = SliceSource::new(&bytes);
    let mut demux = IsoBmff::open(&mut source).expect("open the fixture");
    let stream = demux.streams().first().expect("one track").clone();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet(&mut source).expect("read a sample") {
        packets.push(packet);
    }

    let file = io::BufWriter::new(fs::File::create(to).expect("create the larger file"));
    let mut mux = IsoBmffMux::new(file, MuxOptions::default());
    let mut params = stream.params.clone();
    params.track_id = 0;
    let id = mux.add_stream(&params).expect("add the track");
    let mut clock = 0i64;
    for _ in 0..times {
        for packet in &packets {
            let mut packet = packet.clone();
            let offset = packet.pts - packet.dts;
            packet.track_id = id;
            packet.dts = clock;
            packet.pts = clock + offset;
            clock += i64::from(packet.duration);
            mux.write_packet(&packet).expect("write a sample");
        }
    }
    // The same start as the fixture, and a length left open: the writer
    // fills in the whole track.
    let edits: Vec<Edit> = stream
        .edits
        .iter()
        .map(|edit| Edit {
            segment_duration: 0,
            ..*edit
        })
        .collect();
    mux.set_edits(id, edits).expect("set the edits");
    let mut file = mux.finish_into().expect("finish the larger file");
    io::Write::flush(&mut file).expect("flush the larger file");
}

/// The tracks of [`stream`], by their number in the file.
pub(crate) const PICTURE: u32 = 1;
pub(crate) const SOUND: u32 = 2;

/// Ticks per second of the two tracks of [`stream`].
pub(crate) const PICTURE_SCALE: i64 = 12_800;
pub(crate) const SOUND_SCALE: i64 = 44_100;

/// One piece of [`stream`] lasts 12 pictures.
pub(crate) const PIECE_SECONDS: f64 = 0.48;

/// A stream cut into pieces: the piece that describes it, then the others.
#[derive(Clone)]
pub(crate) struct Stream {
    pub(crate) init: Vec<u8>,
    pub(crate) pieces: Vec<Vec<u8>>,
}

impl Stream {
    /// Changes the decode time each track has at the start of each piece.
    /// `to` is given the piece's number, the track and its time in ticks.
    pub(crate) fn retime(&mut self, to: impl Fn(usize, u32, i64) -> i64) {
        for (number, piece) in self.pieces.iter_mut().enumerate() {
            retime(piece, |track, time| to(number, track, time));
        }
    }

    /// Lays every piece out anew. `holds` says whether a piece has a track.
    pub(crate) fn lay_out(&mut self, layout: Layout, holds: impl Fn(usize, u32) -> bool) {
        for (number, piece) in self.pieces.iter_mut().enumerate() {
            let fragments = layout.fragments().iter().map(|tracks| {
                let kept = tracks.iter().filter(|track| holds(number, **track));
                kept.copied().collect()
            });
            *piece = lay_out(piece, &fragments.collect::<Vec<Vec<u32>>>());
        }
    }

    /// Puts so many pieces at a time into one file, end to end.
    pub(crate) fn in_files_of(&mut self, pieces: usize) {
        self.pieces = self.pieces.chunks(pieces).map(<[_]>::concat).collect();
    }

    /// The whole stream as one file.
    pub(crate) fn as_one_file(&self) -> Vec<u8> {
        [&self.init[..], &self.pieces.concat()].concat()
    }

    /// Reads the first pieces as the one file they were cut from.
    pub(crate) fn read(&self, pieces: usize) -> Movie {
        let mut bytes = self.init.clone();
        for piece in &self.pieces[..pieces] {
            bytes.extend_from_slice(piece);
        }
        read_bytes(&bytes).expect("read the stream")
    }

    /// Writes the pieces into `dir` and returns their paths, the piece that
    /// describes the stream first.
    pub(crate) fn write(&self, dir: &Path) -> Vec<PathBuf> {
        let mut paths = vec![dir.join("init.mp4")];
        fs::write(&paths[0], &self.init).expect("write the init piece");
        for (number, piece) in self.pieces.iter().enumerate() {
            let path = dir.join(format!("piece-{number:04}.m4s"));
            fs::write(&path, piece).expect("write a piece");
            paths.push(path);
        }
        paths
    }
}

/// Makes a stream of `pieces` pieces out of the fixtures' samples: in each,
/// 12 pictures and the sound that goes with them, the picture first. `heard`
/// says which pieces have sound. Written with Cutlass's writer, and cut up
/// where a fragment starts.
pub(crate) fn stream(pieces: usize, heard: impl Fn(usize) -> bool) -> Stream {
    let load = |name: &str| {
        let bytes = fs::read(fixture(name)).expect("read the fixture");
        let mut source = SliceSource::new(&bytes);
        let mut demux = IsoBmff::open(&mut source).expect("open the fixture");
        let params = demux.streams().first().expect("one track").params.clone();
        let mut packets = Vec::new();
        while let Some(packet) = demux.read_packet(&mut source).expect("read a sample") {
            packets.push(packet);
        }
        (params, packets)
    };
    let (picture, pictures) = load("h264.frag.mp4");
    let (sound, sounds) = load("aac.frag.m4a");
    assert_eq!(i64::from(picture.timescale.get()), PICTURE_SCALE);
    assert_eq!(i64::from(sound.timescale.get()), SOUND_SCALE);

    let mut mux = IsoBmffMux::new(
        io::Cursor::new(Vec::new()),
        MuxOptions {
            fragmented: true,
            // One piece's worth, so that every key frame starts a piece.
            fragment_millis: 480,
            ..MuxOptions::default()
        },
    );
    for (params, id) in [(picture, PICTURE), (sound, SOUND)] {
        let params = StreamParams {
            track_id: id,
            ..params
        };
        assert_eq!(mux.add_stream(&params).expect("add a track"), id);
    }
    let mut clocks = [0i64; 2];
    let mut write = |packet: &Packet, id: u32, clock: &mut i64| {
        let mut packet = packet.clone();
        let offset = packet.pts - packet.dts;
        packet.track_id = id;
        packet.dts = *clock;
        packet.pts = *clock + offset;
        *clock += i64::from(packet.duration);
        mux.write_packet(&packet).expect("write a sample");
    };
    // The last of the fixture's packets is a short one.
    let mut sounds = sounds[..44].iter().cycle();
    for number in 0..pieces {
        for packet in &pictures[..12] {
            write(packet, PICTURE, &mut clocks[0]);
        }
        // As much sound as the pieces with sound have of picture.
        if heard(number) {
            let behind = (0..number).filter(|piece| !heard(*piece)).count() as i64;
            let until = clocks[0] - behind * 12 * 512;
            while clocks[1] * PICTURE_SCALE < until * SOUND_SCALE {
                write(sounds.next().expect("a packet"), SOUND, &mut clocks[1]);
            }
        }
    }
    let bytes = mux.finish_into().expect("finish the stream").into_inner();

    let mut init = Vec::new();
    let mut cut: Vec<Vec<u8>> = Vec::new();
    for (kind, range) in children(&bytes) {
        match &kind {
            b"moof" => cut.push(bytes[range].to_vec()),
            b"mdat" => cut
                .last_mut()
                .expect("a fragment")
                .extend_from_slice(&bytes[range]),
            // Indexes of times that a test is about to change.
            b"sidx" | b"mfra" => {}
            _ if cut.is_empty() => init.extend_from_slice(&bytes[range]),
            other => panic!("a box {other:?} among the fragments"),
        }
    }
    assert_eq!(cut.len(), pieces, "one fragment in each piece");
    Stream { init, pieces: cut }
}

/// How the pieces of a stream hold their two tracks. [`stream`] makes the
/// first of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// One fragment, the picture's samples before the sound's.
    PictureFirst,
    /// One fragment, the sound's samples before the picture's.
    SoundFirst,
    /// A fragment for the picture, then one for the sound.
    Apart,
    /// A fragment for the sound, then one for the picture.
    ApartSoundFirst,
}

impl Layout {
    pub(crate) const ALL: [Self; 4] = [
        Self::PictureFirst,
        Self::SoundFirst,
        Self::Apart,
        Self::ApartSoundFirst,
    ];

    /// The fragments of a piece, each with its tracks in order.
    fn fragments(self) -> &'static [&'static [u32]] {
        match self {
            Self::PictureFirst => &[&[PICTURE, SOUND]],
            Self::SoundFirst => &[&[SOUND, PICTURE]],
            Self::Apart => &[&[PICTURE], &[SOUND]],
            Self::ApartSoundFirst => &[&[SOUND], &[PICTURE]],
        }
    }
}

/// Lays a piece made by [`stream`] out anew, in these fragments. A track
/// the piece does not have is passed over.
fn lay_out(piece: &[u8], fragments: &[Vec<u32>]) -> Vec<u8> {
    let boxes = children(piece);
    let find = |wanted: &[u8; 4]| {
        let (_, range) = boxes
            .iter()
            .find(|(kind, _)| kind == wanted)
            .expect("a box of the piece");
        piece[range.clone()].to_vec()
    };
    let (moof, mdat) = (find(b"moof"), find(b"mdat"));
    let boxed = |kind: &[u8; 4], body: &[u8]| {
        let size = u32::try_from(body.len() + 8).expect("a small box");
        [&size.to_be_bytes(), &kind[..], body].concat()
    };
    let mut header = Vec::new();
    // Each track's description, where in it the place of its samples is
    // stated, and its samples.
    let mut parts: Vec<(Vec<u8>, usize, Vec<u8>)> = Vec::new();
    let mut starts = Vec::new();
    for (kind, range) in children(&moof[8..]) {
        let bytes = moof[8..][range].to_vec();
        if &kind != b"traf" {
            header = bytes;
            continue;
        }
        let runs: Vec<_> = children(&bytes[8..])
            .into_iter()
            .filter(|(kind, _)| kind == b"trun")
            .collect();
        assert_eq!(runs.len(), 1, "one run of samples");
        // After the box's header, version, flags and number of samples.
        let at = 8 + runs[0].1.start + 16;
        let offset = u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four"));
        starts.push(offset as usize - moof.len());
        parts.push((bytes, at, Vec::new()));
    }
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(mdat.len());
        parts[index].2 = mdat[*start..end].to_vec();
    }
    let fragment = |tracks: &Vec<u32>| {
        // The picture is the first track of a piece, the sound the second.
        let mut parts: Vec<_> = tracks
            .iter()
            .filter_map(|track| parts.get(*track as usize - 1).cloned())
            .collect();
        if parts.is_empty() {
            return Vec::new();
        }
        let head = 8 + header.len() + parts.iter().map(|part| part.0.len()).sum::<usize>();
        let mut offset = head + 8;
        let mut body = header.clone();
        let mut media = Vec::new();
        for (traf, at, samples) in &mut parts {
            let place = u32::try_from(offset).expect("a small piece");
            traf[*at..*at + 4].copy_from_slice(&place.to_be_bytes());
            body.extend_from_slice(traf);
            media.extend_from_slice(samples);
            offset += samples.len();
        }
        [boxed(b"moof", &body), boxed(b"mdat", &media)].concat()
    };
    fragments.iter().flat_map(fragment).collect()
}

/// The boxes in `bytes`, each with its kind and where it lies.
fn children(bytes: &[u8]) -> Vec<([u8; 4], std::ops::Range<usize>)> {
    let mut found = Vec::new();
    let mut at = 0usize;
    while at < bytes.len() {
        let kind = bytes[at + 4..at + 8].try_into().expect("four bytes");
        let size = match u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes")) {
            1 => usize::try_from(u64::from_be_bytes(
                bytes[at + 8..at + 16].try_into().expect("eight bytes"),
            ))
            .expect("a size that fits"),
            size => size as usize,
        };
        assert!(size >= 8 && at + size <= bytes.len(), "a box of {size}");
        found.push((kind, at..at + size));
        at += size;
    }
    found
}

/// Rewrites the decode times (`tfdt`) of a piece in place.
fn retime(piece: &mut [u8], to: impl Fn(u32, i64) -> i64) {
    for (_, moof) in children(piece)
        .into_iter()
        .filter(|(kind, _)| kind == b"moof")
    {
        let inside = moof.start + 8;
        let trafs = children(&piece[inside..moof.end]);
        for (_, traf) in trafs.into_iter().filter(|(kind, _)| kind == b"traf") {
            let inside = inside + traf.start + 8;
            let parts = children(&piece[inside..inside + traf.len() - 8]);
            let of = |wanted: &[u8; 4]| {
                let (_, range) = parts
                    .iter()
                    .find(|(kind, _)| kind == wanted)
                    .expect("a box of the fragment");
                inside + range.start + 8
            };
            // Both boxes start with a version and flags of four bytes.
            let header = of(b"tfhd") + 4;
            let track = u32::from_be_bytes(piece[header..header + 4].try_into().expect("four"));
            let time = of(b"tfdt");
            assert_eq!(piece[time], 1, "a time of eight bytes");
            let time = &mut piece[time + 4..time + 12];
            let was = u64::from_be_bytes((&*time).try_into().expect("eight bytes"));
            let new = to(track, i64::try_from(was).expect("a time that fits"));
            let new = u64::try_from(new).expect("a time from zero on");
            time.copy_from_slice(&new.to_be_bytes());
        }
    }
}

/// The top-level boxes of a file, in order, by their four letters.
pub(crate) fn boxes(path: &Path) -> Vec<String> {
    let bytes = fs::read(path).expect("read the file");
    let mut names = Vec::new();
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
        names.push(String::from_utf8_lossy(&bytes[at + 4..at + 8]).into_owned());
        let size = match size {
            0 => bytes.len() - at,
            1 => usize::try_from(u64::from_be_bytes(
                bytes[at + 8..at + 16].try_into().expect("eight bytes"),
            ))
            .expect("a size that fits"),
            size => size as usize,
        };
        assert!(size >= 8, "a box of {size} bytes at {at}");
        at += size;
    }
    assert_eq!(at, bytes.len(), "the boxes do not fill the file");
    names
}

/// Whether `needle` occurs in the file: a box by its four letters, where
/// the letters are unlikely to turn up in media by chance.
pub(crate) fn mentions(path: &Path, needle: &[u8]) -> bool {
    let bytes = fs::read(path).expect("read the file");
    bytes.windows(needle.len()).any(|window| window == needle)
}

/// The time a picture or a sound may be off by: the rounding of one tick of
/// a movie timescale, with room to spare. A frame of the fixtures is 40 ms.
const TIMING_SLACK: f64 = 0.0005;

/// One frame of the fixtures' video, the most a file's length may differ.
pub(crate) const ONE_FRAME: f64 = 0.04;

/// Says whether `output` holds exactly the tracks in `expected`, in that
/// order, and plays them as the inputs did.
///
/// For every track: the same codec, sample entry, codec configuration,
/// size or sound format and timescale; the same number of samples; every
/// sample byte for byte, with its length, its distance from decode to
/// show and its key-frame mark; decode times that start at zero and follow
/// on. And across the tracks: every sample is shown at the moment its
/// input showed it, less the empty stretch the inputs began with, if any.
pub(crate) fn same_media(output: &Movie, expected: &[&Track]) -> Result<(), String> {
    if output.tracks.len() != expected.len() {
        return Err(format!(
            "{} tracks, expected {}",
            output.tracks.len(),
            expected.len()
        ));
    }
    // The inputs' own start, when even the earliest of them is late.
    let late_by = expected
        .iter()
        .filter_map(|track| track.shown().into_iter().reduce(f64::min))
        .reduce(f64::min)
        .unwrap_or(0.0)
        .max(0.0);

    for (index, (got, want)) in output.tracks.iter().zip(expected).enumerate() {
        let what = if want.is_video() { "video" } else { "audio" };
        let track = format!("track {} ({what})", index + 1);
        if got.codec != want.codec || got.entry != want.entry {
            return Err(format!(
                "{track}: codec {:?} \"{}\", expected {:?} \"{}\"",
                got.codec,
                String::from_utf8_lossy(&got.entry),
                want.codec,
                String::from_utf8_lossy(&want.entry)
            ));
        }
        if got.kind != want.kind {
            return Err(format!("{track}: {:?}, expected {:?}", got.kind, want.kind));
        }
        if got.timescale != want.timescale {
            return Err(format!(
                "{track}: timescale {}, expected {}",
                got.timescale, want.timescale
            ));
        }
        if got.extradata != want.extradata {
            return Err(format!("{track}: the codec configuration differs"));
        }
        if got.samples.len() != want.samples.len() {
            return Err(format!(
                "{track}: {} samples, expected {}",
                got.samples.len(),
                want.samples.len()
            ));
        }
        let mut clock = 0i64;
        for (number, (got, want)) in got.samples.iter().zip(&want.samples).enumerate() {
            if got.payload != want.payload {
                return Err(format!("{track}: sample {number} differs in its bytes"));
            }
            if got.duration != want.duration {
                return Err(format!(
                    "{track}: sample {number} lasts {}, expected {}",
                    got.duration, want.duration
                ));
            }
            if got.pts - got.dts != want.pts - want.dts {
                return Err(format!(
                    "{track}: sample {number} is shown {} after it is decoded, expected {}",
                    got.pts - got.dts,
                    want.pts - want.dts
                ));
            }
            if got.keyframe != want.keyframe {
                return Err(format!("{track}: sample {number} key-frame mark differs"));
            }
            if got.dts != clock {
                return Err(format!(
                    "{track}: sample {number} is decoded at {}, expected {clock}",
                    got.dts
                ));
            }
            clock += i64::from(got.duration);
        }
        for (number, (got, want)) in got.shown().into_iter().zip(want.shown()).enumerate() {
            let want = want - late_by;
            if (got - want).abs() > TIMING_SLACK {
                return Err(format!(
                    "{track}: sample {number} is shown at {got:.4} s, expected {want:.4} s"
                ));
            }
        }
        let (got, want) = (got.ends(), want.ends() - late_by);
        if (got - want).abs() > TIMING_SLACK {
            return Err(format!("{track}: ends at {got:.4} s, expected {want:.4} s"));
        }
    }
    Ok(())
}

/// Says whether a file is a plain MP4: one index, after the media, and no
/// fragments.
pub(crate) fn plain_layout(path: &Path, major_brand: &[u8; 4]) -> Result<(), String> {
    let names = boxes(path);
    let wanted = ["ftyp", "mdat", "moov"];
    let found: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| *name != "free")
        .collect();
    if found != wanted {
        return Err(format!("boxes {names:?}, expected {wanted:?}"));
    }
    for fragment in [&b"moof"[..], b"mvex", b"sidx"] {
        if mentions(path, fragment) {
            return Err(format!(
                "the file mentions \"{}\"",
                String::from_utf8_lossy(fragment)
            ));
        }
    }
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    if &bytes[8..12] != major_brand {
        return Err(format!(
            "major brand \"{}\", expected \"{}\"",
            String::from_utf8_lossy(&bytes[8..12]),
            String::from_utf8_lossy(major_brand)
        ));
    }
    Ok(())
}
