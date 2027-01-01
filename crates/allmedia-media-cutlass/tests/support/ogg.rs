//! Ogg files, taken apart and put together again, and what is heard of the
//! Opus in any kind of file.

use std::{fs, io::Cursor, path::Path};

use cutlass_container::Demux as _;
use cutlass_ogg::{
    OggDemux, OpusHead, packet_samples,
    page::{self, encode, lacing_for},
};

use super::webm;

/// A page, with what is said in front of it.
#[derive(Debug, Clone)]
pub(crate) struct Page {
    pub(crate) flags: u8,
    pub(crate) granule: i64,
    pub(crate) serial: u32,
    pub(crate) sequence: u32,
    pub(crate) lacing: Vec<u8>,
    pub(crate) body: Vec<u8>,
}

impl Page {
    /// A page that holds one packet.
    pub(crate) fn of(flags: u8, granule: i64, sequence: u32, body: &[u8]) -> Self {
        Self {
            flags,
            granule,
            serial: 7,
            sequence,
            lacing: lacing_for(body.len()),
            body: body.to_vec(),
        }
    }

    pub(crate) fn bytes(&self) -> Vec<u8> {
        encode(
            self.flags,
            self.granule,
            self.serial,
            self.sequence,
            &self.lacing,
            &self.body,
        )
    }
}

/// The pages of a file that is whole.
pub(crate) fn pages(mut bytes: &[u8]) -> Vec<Page> {
    let mut pages = Vec::new();
    while !bytes.is_empty() {
        let header = page::parse_header(bytes).expect("a page");
        let start = 27 + usize::from(header.segments);
        let lacing = bytes[27..start].to_vec();
        let size = start + lacing.iter().map(|size| usize::from(*size)).sum::<usize>();
        assert!(page::verify(&bytes[..size], &header), "a page is spoiled");
        pages.push(Page {
            flags: header.flags,
            granule: header.granule,
            serial: header.serial,
            sequence: header.sequence,
            lacing,
            body: bytes[start..size].to_vec(),
        });
        bytes = &bytes[size..];
    }
    pages
}

pub(crate) fn joined(pages: &[Page]) -> Vec<u8> {
    pages.iter().flat_map(Page::bytes).collect()
}

/// What is heard of the one track of Opus in a file, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Heard {
    pub(crate) head: OpusHead,
    pub(crate) packets: Vec<Vec<u8>>,
    /// How many samples are to be heard.
    pub(crate) samples: i64,
}

impl Heard {
    fn of(settings: &[u8], packets: Vec<Vec<u8>>, left_out: i64) -> Self {
        let samples = packets.iter().map(|packet| packet_samples(packet));
        let samples: i64 = samples.map(|n| i64::from(n.expect("a packet"))).sum();
        Self {
            head: OpusHead::parse(settings, 0).expect("the settings"),
            packets,
            samples: samples - left_out,
        }
    }
}

/// Reads a file of any kind that has a track of Opus.
pub(crate) fn heard(path: &Path) -> Heard {
    let bytes = fs::read(path).expect("read the file");
    if bytes.starts_with(b"OggS") {
        return in_ogg(&bytes);
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        let tracks = webm::read(path);
        let track = tracks.iter().find(|track| track.codec() == "A_OPUS");
        let track = track.expect("a track of Opus");
        let settings = track.element(&[cutlass_matroska::ids::CODEC_PRIVATE]);
        let settings = settings.expect("settings");
        let skip = i64::from(OpusHead::parse(&settings, 0).expect("settings").pre_skip);
        // What is left out is said twice, in samples and as a time.
        let delay = track.entry.codec_delay * 48 / 1_000_000;
        assert_eq!(i64::try_from(delay), Ok(skip));
        let padding = i64::try_from(track.padding.unwrap_or(0)).expect("small");
        let packets = track.blocks.iter().map(|block| block.bytes.clone());
        return Heard::of(&settings, packets.collect(), skip + padding);
    }
    let movie = super::read(path).expect("read the movie");
    let track = movie.audio();
    let total: i64 = track.samples.iter().map(|s| i64::from(s.duration)).sum();
    let packets: Vec<Vec<u8>> = track.samples.iter().map(|s| s.payload.clone()).collect();
    let played = track.edits.iter().find(|edit| edit.media_time.is_some());
    let played = played.expect("an edit");
    let start = played.media_time.expect("a start");
    // In a scale that the 48,000 go into.
    let length = played.segment_duration * 48_000 / u64::from(track.movie_timescale);
    let length = i64::try_from(length).expect("small");
    assert_eq!(start + length, total, "the edit ends with the last sample");
    let mut heard = Heard::of(&in_ogg_order(&track.extradata), packets, 0);
    assert_eq!(start, i64::from(heard.head.pre_skip));
    heard.samples = length;
    heard
}

/// The settings of an MP4 as they are in an Ogg file, where numbers have their
/// small end in front.
fn in_ogg_order(settings: &[u8]) -> Vec<u8> {
    let (fixed, table) = settings.split_at(11);
    let mut out = [b"OpusHead\x01", &fixed[1..2]].concat();
    for number in [&fixed[2..4], &fixed[4..8], &fixed[8..10]] {
        out.extend(number.iter().rev());
    }
    [&out[..], &fixed[10..], table].concat()
}

fn in_ogg(bytes: &[u8]) -> Heard {
    let len = u64::try_from(bytes.len()).expect("small");
    let mut demux = OggDemux::open(Cursor::new(bytes.to_vec()), len).expect("an Ogg file");
    assert_eq!(demux.streams().len(), 1);
    assert!(!demux.chained());
    let info = demux.opus(0).expect("Opus").clone();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().expect("a packet") {
        packets.push(packet.into_bytes());
    }
    let lost = demux.crc_failures() + demux.lost_pages() + demux.dropped_pieces();
    assert_eq!(
        (lost, demux.granule_drift(), demux.skipped_bytes()),
        (0, 0, 0)
    );
    let played = info.end.expect("an end") - info.start.expect("a start");
    Heard {
        samples: played - i64::from(info.head.pre_skip),
        head: info.head,
        packets,
    }
}

/// The comments in an Ogg Opus file.
pub(crate) fn comments(path: &Path) -> Vec<String> {
    let bytes = fs::read(path).expect("read the file");
    let len = u64::try_from(bytes.len()).expect("small");
    let demux = OggDemux::open(Cursor::new(bytes), len).expect("an Ogg file");
    demux.tags(0).expect("Opus").comments.clone()
}
