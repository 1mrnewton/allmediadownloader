//! WebM and Matroska files: read back with Cutlass's own reader, and made
//! from the fixtures by changing what they are made of.

use std::{fs, io::Cursor, path::Path};

use cutlass_container::Demux as _;
use cutlass_matroska::{
    MatroskaDemux,
    ebml::{self, Children, Size, put_bytes, put_id, put_master, put_uint, put_uint8},
    ids,
    meta::TrackEntry,
};

/// One block as a file holds it. Times are in nanoseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Block {
    pub(crate) bytes: Vec<u8>,
    pub(crate) at: i64,
    pub(crate) lasts: Option<i64>,
    pub(crate) key: bool,
}

/// One track read back from a file.
#[derive(Debug, Clone)]
pub(crate) struct Track {
    pub(crate) entry: TrackEntry,
    /// The contents of its `TrackEntry`, as they are.
    pub(crate) raw: Vec<u8>,
    /// Samples at its end that are not to be heard.
    pub(crate) padding: Option<u64>,
    pub(crate) blocks: Vec<Block>,
}

impl Track {
    pub(crate) fn codec(&self) -> String {
        String::from_utf8_lossy(&self.entry.codec_id).into_owned()
    }

    /// The contents of an element of its description, by the ids that lead
    /// there.
    pub(crate) fn element(&self, path: &[u32]) -> Option<Vec<u8>> {
        let mut contents = self.raw.clone();
        for id in path {
            let found = Children::new(&contents).flatten().find(|c| c.id == *id);
            contents = found?.data.to_vec();
        }
        Some(contents)
    }
}

/// Reads a file: every track, and every block of it.
pub(crate) fn read(path: &Path) -> Vec<Track> {
    let bytes = fs::read(path).expect("read the file");
    read_bytes(&bytes).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

pub(crate) fn read_bytes(bytes: &[u8]) -> Result<Vec<Track>, String> {
    let len = u64::try_from(bytes.len()).expect("small");
    let reader = Cursor::new(bytes.to_vec());
    let mut demux = MatroskaDemux::open(reader, len).map_err(|error| error.to_string())?;
    let scale = i64::from(demux.clock().timescale().ticks_per_second());
    let time = |ticks: i64| ticks * (1_000_000_000 / scale);
    let raw = Segment::of(bytes).tracks();
    let entries = demux.track_entries().iter().zip(demux.streams()).zip(raw);
    let mut tracks: Vec<Track> = entries
        .map(|((entry, stream), raw)| Track {
            entry: entry.clone(),
            raw,
            padding: stream.trim().trailing_padding(),
            blocks: Vec::new(),
        })
        .collect();
    while let Some(packet) = demux.read_packet().map_err(|error| error.to_string())? {
        let number = u64::from(packet.stream());
        let track = tracks.iter_mut().find(|track| track.entry.number == number);
        let track = track.ok_or("a block of a track the file does not list")?;
        track.blocks.push(Block {
            at: time(packet.timestamp().presentation().unwrap_or(-1)),
            lasts: packet.timestamp().duration().map(time),
            key: packet.keyframe(),
            bytes: packet.into_bytes(),
        });
    }
    Ok(tracks)
}

/// A file taken apart into the elements it is made of.
#[derive(Debug, Clone)]
pub(crate) struct Segment {
    head: Vec<u8>,
    /// The elements of the segment, each with its contents.
    pub(crate) parts: Vec<(u32, Vec<u8>)>,
}

impl Segment {
    pub(crate) fn of(bytes: &[u8]) -> Self {
        let (id, name) = ebml::read_id(bytes).expect("an id");
        assert_eq!(id, ids::EBML);
        let (size, width) = ebml::read_size(&bytes[name..]).expect("a size");
        let Size::Known(size) = size else {
            panic!("a header without a size")
        };
        let end = name + width + usize::try_from(size).expect("small");
        let rest = &bytes[end..];
        let (id, name) = ebml::read_id(rest).expect("an id");
        assert_eq!(id, ids::SEGMENT);
        let (_, width) = ebml::read_size(&rest[name..]).expect("a size");
        let parts = Children::new(&rest[name + width..]);
        Self {
            head: bytes[..end].to_vec(),
            parts: parts
                .map(|part| part.expect("a whole element"))
                .map(|part| (part.id, part.data.to_vec()))
                .collect(),
        }
    }

    pub(crate) fn fixture(name: &str) -> Self {
        Self::of(&fs::read(super::fixture(name)).expect("read the fixture"))
    }

    /// The contents of every `TrackEntry`.
    pub(crate) fn tracks(&self) -> Vec<Vec<u8>> {
        let tracks = self.parts.iter().find(|(id, _)| *id == ids::TRACKS);
        let entries = Children::new(&tracks.expect("tracks").1);
        entries
            .flatten()
            .filter(|entry| entry.id == ids::TRACK_ENTRY)
            .map(|entry| entry.data.to_vec())
            .collect()
    }

    /// Changes the contents of every `TrackEntry`.
    pub(crate) fn change_tracks(&mut self, change: impl Fn(&mut Vec<u8>)) {
        let mut all = Vec::new();
        for mut entry in self.tracks() {
            change(&mut entry);
            put_master(&mut all, ids::TRACK_ENTRY, &entry);
        }
        for (id, contents) in &mut self.parts {
            if *id == ids::TRACKS {
                contents.clone_from(&all);
            }
        }
    }

    pub(crate) fn clusters(&self) -> Vec<&[u8]> {
        let clusters = self.parts.iter().filter(|(id, _)| *id == ids::CLUSTER);
        clusters.map(|(_, contents)| &contents[..]).collect()
    }

    /// Everything before the media, and the segment without its size: the
    /// piece that starts a stream.
    pub(crate) fn init(&self) -> Vec<u8> {
        let mut out = self.head.clone();
        put_id(&mut out, ids::SEGMENT);
        out.extend(ebml::UNKNOWN_SIZE);
        for (id, contents) in &self.parts {
            if matches!(*id, ids::INFO | ids::TRACKS) {
                put_bytes(&mut out, *id, contents);
            }
        }
        out
    }

    /// The whole file with a size and without an index.
    pub(crate) fn whole(&self) -> Vec<u8> {
        let mut inside = Vec::new();
        for (id, contents) in &self.parts {
            if matches!(*id, ids::INFO | ids::TRACKS | ids::CLUSTER) {
                put_bytes(&mut inside, *id, contents);
            }
        }
        let mut out = self.head.clone();
        put_master(&mut out, ids::SEGMENT, &inside);
        out
    }

    /// The whole file, with an index in front that leads to its last cluster.
    pub(crate) fn indexed(&self) -> Vec<u8> {
        let (mut front, mut media, mut last) = (Vec::new(), Vec::new(), 0);
        for (id, contents) in &self.parts {
            match *id {
                ids::INFO | ids::TRACKS => put_bytes(&mut front, *id, contents),
                ids::CLUSTER => {
                    last = media.len();
                    put_bytes(&mut media, *id, contents);
                }
                _ => {}
            }
        }
        // It is as long wherever it leads to.
        let cues = |to: usize| {
            let (mut place, mut point) = (Vec::new(), Vec::new());
            put_uint(&mut place, ids::CUE_TRACK, 1);
            let to = u64::try_from(to).expect("small");
            put_uint8(&mut place, ids::CUE_CLUSTER_POSITION, to);
            put_uint(&mut point, ids::CUE_TIME, 0);
            put_master(&mut point, ids::CUE_TRACK_POSITIONS, &place);
            let (mut points, mut cues) = (Vec::new(), Vec::new());
            put_master(&mut points, ids::CUE_POINT, &point);
            put_master(&mut cues, ids::CUES, &points);
            cues
        };
        let cues = cues(front.len() + cues(0).len() + last);
        let mut out = self.head.clone();
        put_master(&mut out, ids::SEGMENT, &[front, cues, media].concat());
        out
    }
}

/// What each block of a file says of its end: how much of it is not to be
/// heard, in nanoseconds.
pub(crate) fn discards(path: &Path) -> Vec<Option<i64>> {
    let segment = Segment::of(&fs::read(path).expect("read the file"));
    let mut all = Vec::new();
    for cluster in segment.clusters() {
        for part in Children::new(cluster).flatten() {
            match part.id {
                ids::SIMPLE_BLOCK => all.push(None),
                ids::BLOCK_GROUP => {
                    let mut parts = Children::new(part.data).flatten();
                    let found = parts.find(|part| part.id == ids::DISCARD_PADDING);
                    all.push(found.map(|part| ebml::int(part.id, part.data).expect("a number")));
                }
                _ => {}
            }
        }
    }
    all
}

/// A cluster as a piece of a stream, with its time moved by so many
/// milliseconds.
pub(crate) fn piece(cluster: &[u8], later: i64) -> Vec<u8> {
    let mut inside = Vec::new();
    for part in Children::new(cluster).map(|part| part.expect("whole")) {
        if part.id == ids::TIMESTAMP {
            let time = ebml::uint(part.id, part.data).expect("a time");
            let time = time.checked_add_signed(later).expect("not before zero");
            put_uint(&mut inside, part.id, time);
        } else {
            put_bytes(&mut inside, part.id, part.data);
        }
    }
    let mut out = Vec::new();
    put_master(&mut out, ids::CLUSTER, &inside);
    out
}

/// How many points the index of a file has.
pub(crate) fn cues(path: &Path) -> usize {
    let segment = Segment::of(&fs::read(path).expect("read the file"));
    let cues = segment.parts.iter().find(|(id, _)| *id == ids::CUES);
    Children::new(&cues.expect("an index").1).flatten().count()
}
