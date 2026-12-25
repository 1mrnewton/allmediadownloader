//! Segment index boxes: made here byte by byte, whole and damaged.

#![allow(clippy::unwrap_used)]

use allmedia_dash::{
    Addressing, ByteRange, IndexError, Manifest, SegmentBase, Url, parse, read_sidx,
};

/// A `sidx` box of version 0 or 1. Each piece is its size and its ticks.
fn sidx(version: u8, timescale: u32, start: u64, gap: u64, pieces: &[(u32, u32)]) -> Vec<u8> {
    let mut inside = vec![version, 0, 0, 0];
    inside.extend(1_u32.to_be_bytes());
    inside.extend(timescale.to_be_bytes());
    for number in [start, gap] {
        if version == 0 {
            inside.extend((number as u32).to_be_bytes());
        } else {
            inside.extend(number.to_be_bytes());
        }
    }
    inside.extend([0, 0]);
    inside.extend((pieces.len() as u16).to_be_bytes());
    for (size, ticks) in pieces {
        inside.extend(size.to_be_bytes());
        inside.extend(ticks.to_be_bytes());
        inside.extend(0x9000_0000_u32.to_be_bytes());
    }
    boxed(b"sidx", &inside)
}

fn boxed(kind: &[u8; 4], inside: &[u8]) -> Vec<u8> {
    let mut bytes = (inside.len() as u32 + 8).to_be_bytes().to_vec();
    bytes.extend(kind);
    bytes.extend(inside);
    bytes
}

fn invalid(bytes: &[u8]) -> &'static str {
    match read_sidx(bytes, 0) {
        Err(IndexError::Invalid { reason }) => reason,
        other => panic!("expected a damaged index, got {other:?}"),
    }
}

fn manifest() -> Manifest {
    let address = Url::parse("https://media.example/show/m.mpd").unwrap();
    parse(include_str!("manifests/ondemand.mpd"), &address).unwrap()
}

fn base(manifest: &Manifest, set: usize) -> &SegmentBase {
    let encoding = &manifest.periods[0].adaptation_sets[set].representations[0];
    match &encoding.addressing {
        Addressing::SegmentBase(base) => base,
        other => panic!("expected a SegmentBase, got {other:?}"),
    }
}

const PIECES: [(u32, u32); 4] = [
    (400_000, 51_200),
    (380_000, 51_200),
    (1, 25_600),
    (120_500, 25_600),
];

#[test]
fn the_pieces_and_the_initialization_section_add_up_to_the_file() {
    // The file of the first quality: 820 bytes of initialization section,
    // an index of 80, then the media.
    let file_size = 820 + 80 + PIECES.iter().map(|piece| u64::from(piece.0)).sum::<u64>();
    let manifest = manifest();
    let base = base(&manifest, 0);
    let range = base.index_range.unwrap();
    let bytes = sidx(0, 12_800, 0, 0, &PIECES);
    assert_eq!(bytes.len() as u64, range.length);

    let index = read_sidx(&bytes, range.offset).unwrap();
    let segments = base.segments(&index).unwrap();
    assert_eq!(segments.len(), 4);
    let section = segments.initialization().unwrap().clone();
    let mut position = section.byte_range.unwrap().end();
    assert_eq!(position, range.offset);
    position += range.length;

    let segments: Vec<_> = segments.map(Result::unwrap).collect();
    for segment in &segments {
        assert_eq!(segment.url, base.url);
        let part = segment.byte_range.unwrap();
        assert_eq!(part.offset, position, "no gap and no overlap");
        position = part.end();
    }
    assert_eq!(position, file_size);

    let times: Vec<_> = segments
        .iter()
        .map(|segment| (segment.start.unwrap(), segment.duration.unwrap()))
        .collect();
    assert_eq!(times, [(0.0, 4.0), (4.0, 4.0), (8.0, 2.0), (10.0, 2.0)]);
    let numbers: Vec<_> = segments.iter().map(|segment| segment.number).collect();
    assert_eq!(numbers, [1, 2, 3, 4]);
}

#[test]
fn version_1_counts_in_64_bits() {
    let start = 1 << 40;
    let gap = 1 << 33;
    let bytes = sidx(1, 1000, start, gap, &[(10, 500), (20, 500)]);
    let index = read_sidx(&bytes, 100).unwrap();
    let first = &index.references[0];
    assert_eq!(first.range.offset, 100 + bytes.len() as u64 + gap);
    assert_eq!(first.range.length, 10);
    assert_eq!(first.start, start as f64 / 1000.0);
    assert_eq!(index.references[1].range.offset, first.range.end());
    assert_eq!(index.references[1].start, first.start + 0.5);
}

#[test]
fn times_count_from_the_start_of_the_period() {
    let text = "<MPD><Period><AdaptationSet><Representation><BaseURL>v.mp4</BaseURL>\
        <SegmentBase timescale='10' presentationTimeOffset='50' indexRange='100-143'/>\
        </Representation></AdaptationSet></Period></MPD>";
    let manifest = parse(text, &Url::parse("https://media.example/").unwrap()).unwrap();
    let base = base(&manifest, 0);
    let index = read_sidx(&sidx(0, 1000, 5000, 0, &[(9, 2000)]), 100).unwrap();
    let mut segments = base.segments(&index).unwrap();
    // Without an `Initialization` it is what lies before the index.
    assert_eq!(
        segments.initialization().unwrap().byte_range,
        Some(ByteRange {
            length: 100,
            offset: 0
        })
    );
    let segment = segments.next().unwrap().unwrap();
    assert_eq!(segment.start, Some(0.0));
    assert_eq!(segment.duration, Some(2.0));
}

#[test]
fn boxes_around_the_index_are_passed_over() {
    let index = sidx(0, 1, 0, 0, &[(5, 1)]);
    let mut bytes = boxed(b"styp", b"msdhmsdh");
    let before = bytes.len() as u64;
    // A box with its size in 64 bits.
    bytes.extend([0, 0, 0, 1]);
    bytes.extend(b"free");
    bytes.extend(20_u64.to_be_bytes());
    bytes.extend([7; 4]);
    bytes.extend(&index);
    bytes.extend(b"what follows does not matter");
    let read = read_sidx(&bytes, 1000).unwrap();
    assert_eq!(
        read.references[0].range.offset,
        1000 + before + 20 + index.len() as u64
    );
}

#[test]
fn a_size_of_zero_reaches_to_the_end() {
    let mut bytes = sidx(0, 1, 0, 0, &[(5, 1)]);
    bytes[..4].fill(0);
    let read = read_sidx(&bytes, 0).unwrap();
    assert_eq!(read.references[0].range.offset, bytes.len() as u64);
}

#[test]
fn bytes_without_an_index() {
    assert_eq!(read_sidx(&[], 0), Err(IndexError::NotFound));
    assert_eq!(
        read_sidx(&boxed(b"moov", &[1, 2, 3]), 0),
        Err(IndexError::NotFound)
    );
    assert_eq!(
        read_sidx(b"<html><body>404</body></html>", 0),
        Err(IndexError::NotFound)
    );
    // The index of a WebM file.
    assert_eq!(
        read_sidx(&[0x1c, 0x53, 0xbb, 0x6b, 0x88, 0xbb], 0),
        Err(IndexError::Webm)
    );
}

#[test]
fn an_index_cut_off_anywhere() {
    for version in [0, 1] {
        let bytes = sidx(version, 1000, 0, 0, &PIECES);
        for length in 1..bytes.len() {
            assert_eq!(
                read_sidx(&bytes[..length], 0),
                Err(IndexError::Truncated),
                "version {version}, {length} bytes"
            );
        }
        assert!(read_sidx(&bytes, 0).is_ok());
    }
}

#[test]
fn an_index_that_contradicts_itself() {
    let good = || sidx(0, 1000, 0, 0, &PIECES);
    let with = |at: usize, new: &[u8]| {
        let mut bytes = good();
        bytes[at..at + new.len()].copy_from_slice(new);
        bytes
    };
    assert_eq!(
        invalid(&with(0, &[0, 0, 0, 4])),
        "a box is smaller than its own header"
    );
    assert_eq!(invalid(&with(8, &[2])), "a version that is not known");
    assert_eq!(invalid(&with(16, &[0; 4])), "the timescale is 0");
    assert_eq!(invalid(&with(30, &[0, 0])), "it lists nothing");
    assert_eq!(
        invalid(&with(30, &[0, 5])),
        "it lists more than the box holds"
    );
    for fewer in 1..4 {
        assert_eq!(
            invalid(&with(30, &[0, fewer])),
            "it lists less than the box holds"
        );
    }
    assert_eq!(invalid(&with(32, &[0; 4])), "a piece of no bytes");
    // Bytes after the box do not make up for what it lacks.
    let mut long = with(30, &[0, 5]);
    long.extend([1; 12]);
    assert_eq!(invalid(&long), "it lists more than the box holds");

    let far = "it runs past what 64 bits can count";
    assert_eq!(invalid(&sidx(1, 1, u64::MAX, 0, &[(1, 1)])), far);
    assert_eq!(invalid(&sidx(1, 1, 0, u64::MAX, &[(1, 1)])), far);
    let near = sidx(0, 1, 0, 0, &[(1, 1)]);
    assert!(matches!(
        read_sidx(&near, u64::MAX),
        Err(IndexError::Invalid { .. })
    ));
}

#[test]
fn an_index_that_does_not_fit_its_file() {
    let manifest = manifest();
    let base = base(&manifest, 0);
    let range = base.index_range.unwrap();

    // An index of indexes: its pieces are no media.
    let mut nested = sidx(0, 1000, 0, 0, &PIECES);
    nested[32] |= 0x80;
    let nested = read_sidx(&nested, range.offset).unwrap();
    assert!(nested.references[0].is_index);
    assert_eq!(nested.references[0].range.length, 400_000);
    assert_eq!(base.segments(&nested).err(), Some(IndexError::Nested));

    // Read with an offset that is not where it came from.
    let bytes = sidx(0, 1000, 0, 0, &PIECES);
    let misplaced = read_sidx(&bytes, 0).unwrap();
    assert!(matches!(
        base.segments(&misplaced).err(),
        Some(IndexError::Invalid { .. })
    ));
}

#[test]
fn an_index_at_the_very_start_leaves_no_place_for_the_initialization_section() {
    let read = |inner: &str| {
        let text = format!(
            "<MPD><Period><AdaptationSet><Representation><BaseURL>v.mp4</BaseURL>{inner}\
             </Representation></AdaptationSet></Period></MPD>"
        );
        parse(&text, &Url::parse("https://media.example/").unwrap()).unwrap()
    };
    let index = read_sidx(&sidx(0, 1, 0, 0, &[(9, 1)]), 0).unwrap();
    for inner in [
        "<SegmentBase indexRange='0-43'/>",
        "<SegmentBase/>",
        // Names the whole file, which is no place in it.
        "<SegmentBase indexRange='0-43'><Initialization/></SegmentBase>",
    ] {
        let manifest = read(inner);
        assert_eq!(
            base(&manifest, 0).segments(&index).err(),
            Some(IndexError::NoInitialization),
            "{inner}"
        );
    }
    let overlapping =
        read("<SegmentBase indexRange='0-43'><Initialization range='0-50'/></SegmentBase>");
    assert!(matches!(
        base(&overlapping, 0).segments(&index).err(),
        Some(IndexError::Invalid { .. })
    ));
    let elsewhere =
        read("<SegmentBase indexRange='0-43'><Initialization sourceURL='i.mp4'/></SegmentBase>");
    let segments = base(&elsewhere, 0).segments(&index).unwrap();
    let section = segments.initialization().unwrap();
    assert_eq!(section.url.as_str(), "https://media.example/i.mp4");
}
