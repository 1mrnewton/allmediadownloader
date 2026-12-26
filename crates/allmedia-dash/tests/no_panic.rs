//! More than a hundred thousand broken manifests and segment indexes. The
//! parser may refuse them or read them; the only thing it may not do is
//! panic.
//!
//! The inputs come from a small generator with a fixed seed, so a failure
//! can be reproduced: the failing input is in the panic message.

#![allow(clippy::unwrap_used)]

use allmedia_dash::{
    Addressing, DashError, Limits, SegmentIndex, Url, parse_with, protection, read_sidx,
};

/// A xorshift generator: enough for shuffling bytes, and the same on every
/// run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number below `bound`, or 0 when `bound` is 0.
    fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next() % bound as u64) as usize
        }
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const SEEDS: &[&str] = &[
    include_str!("manifests/number.mpd"),
    include_str!("manifests/timeline.mpd"),
    include_str!("manifests/ondemand.mpd"),
    include_str!("manifests/list.mpd"),
    include_str!("manifests/single.mpd"),
    include_str!("manifests/live.mpd"),
    include_str!("manifests/protected.mpd"),
];

/// Values a mutation puts between two quotes: numbers that do not fit, times
/// and links that cannot be read, and valid ones in the wrong place.
const VALUES: &[&str] = &[
    "",
    "0",
    "1",
    "-1",
    "2",
    "7",
    "1000",
    "90000",
    "999999999999",
    "4294967296",
    "9223372036854775808",
    "18446744073709551614",
    "18446744073709551615",
    "18446744073709551616",
    "99999999999999999999999999999999999999999",
    "1.5",
    "1e9",
    "NaN",
    "PT0S",
    "PT1S",
    "PT0.000000001S",
    "PT18446744073709551615S",
    "PT18446744073709551616S",
    "P213503982334601DT7H",
    "P1Y",
    "PT",
    "0-0",
    "0-99",
    "5-1",
    "0-18446744073709551614",
    "18446744073709551614-18446744073709551614",
    "30/0",
    "30000/1001",
    "$Number$",
    "$Time$",
    "$Number%05d$/$Time$",
    "$Number%099999999999d$",
    "$Number%07d$$Bandwidth$$RepresentationID$",
    "http://a$Number$.example/",
    "http://media.example:$Number$/",
    "$Number$://x",
    "$",
    "$$",
    "$$$",
    "a$b$c",
    "https://[::1/x",
    "https://[::$Time$]/",
    "//",
    "../../../..",
    "?q",
    "data:,",
    "dynamic",
    "static",
    "urn:mpeg:dash:mp4protection:2011",
    "urn:mpeg:dash:resolve-to-zero:2013",
    "&amp;&lt;&#65;&#x1F600;",
    "&",
    "&#x;",
    "&nope;",
    "é漢字\u{1f600}",
    "\u{0}\u{202e}",
];

/// Pieces a mutation drops in anywhere.
const PIECES: &[&str] = &[
    "<",
    ">",
    "/>",
    "</",
    "'",
    "\"",
    "=",
    "&",
    ";",
    "<!--",
    "-->",
    "<![CDATA[",
    "]]>",
    "<?",
    "?>",
    "<!DOCTYPE x>",
    "<!",
    "<MPD>",
    "</MPD>",
    "<Period>",
    "<Period/>",
    "</Period>",
    "<AdaptationSet>",
    "</AdaptationSet>",
    "<Representation id='x' bandwidth='1'/>",
    "<Representation/>",
    "<BaseURL>x/</BaseURL>",
    "<BaseURL/>",
    "<BaseURL>https://[</BaseURL>",
    "<SegmentBase/>",
    "<SegmentBase indexRange='10-20'/>",
    "<SegmentList/>",
    "<SegmentURL/>",
    "<SegmentURL media='z'/>",
    "<SegmentTemplate media='$Number$' duration='1'/>",
    "<SegmentTemplate media='$Time$'>",
    "</SegmentTemplate>",
    "<SegmentTimeline>",
    "</SegmentTimeline>",
    "<SegmentTimeline/>",
    "<S d='1'/>",
    "<S t='5' d='1' r='-1'/>",
    "<S t='18446744073709551000' d='500' r='1'/>",
    "<S d='18446744073709551615' r='-1'/>",
    "<S n='18446744073709551615' d='1' r='-1'/>",
    "<Initialization range='0-5'/>",
    "<ContentProtection/>",
    " x:href='y'",
    " duration='PT5S'",
    " duration='5'",
    " endNumber='3'",
    " startNumber='18446744073709551615'",
    " presentationTimeOffset='18446744073709551615'",
    " timescale='18446744073709551615'",
    " start='PT18446744073709551615S'",
    "\u{feff}",
    "\0",
    "\r\n",
    "é",
    "\u{1f600}",
];

const ADDRESSES: &[&str] = &[
    "https://media.example/vod/show/manifest.mpd?token=abc",
    "http://127.0.0.1:8080/",
    "file:///tmp/manifest.mpd",
    "data:application/dash+xml,x",
];

/// Where the values between two quotes are.
fn quoted(text: &[u8]) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut open: Option<(usize, u8)> = None;
    for (at, byte) in text.iter().enumerate() {
        match open {
            None if matches!(byte, b'"' | b'\'') => open = Some((at + 1, *byte)),
            Some((start, quote)) if quote == *byte => {
                found.push((start, at));
                open = None;
            }
            _ => {}
        }
    }
    found
}

/// Where the tags are, from `<` to past the `>`.
fn tags(text: &[u8]) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut open = None;
    for (at, byte) in text.iter().enumerate() {
        match byte {
            b'<' => open = Some(at),
            b'>' => found.extend(open.take().map(|start| (start, at + 1))),
            _ => {}
        }
    }
    found
}

/// Changes `text` in place, a few bytes, one value or one tag at a time.
fn mutate(text: &mut Vec<u8>, random: &mut Random) {
    match random.below(12) {
        // Overwrite a byte with any byte.
        0 => {
            if !text.is_empty() {
                let at = random.below(text.len());
                text[at] = random.next() as u8;
            }
        }
        // Cut a stretch out.
        1 => {
            let start = random.below(text.len());
            let end = (start + random.below(40)).min(text.len());
            text.drain(start..end);
        }
        // Drop a piece in anywhere.
        2 => {
            let at = random.below(text.len() + 1);
            text.splice(at..at, random.pick(PIECES).bytes());
        }
        // Cut the end off.
        3 => {
            let keep = random.below(text.len() + 1);
            text.truncate(keep);
        }
        // Remove, repeat or move a tag, or put a piece before it. Many of
        // these leave the XML in order, so they reach what comes after it.
        4..=7 => {
            let tags = tags(text);
            if tags.is_empty() {
                return;
            }
            let (start, end) = *random.pick(&tags);
            let (to, _) = *random.pick(&tags);
            match random.below(4) {
                0 => {
                    text.drain(start..end);
                }
                1 => {
                    let copy = text[start..end].to_vec();
                    text.splice(to..to, copy);
                }
                2 => {
                    text.splice(to..to, random.pick(PIECES).bytes());
                }
                // Into the tag, before its end.
                _ => {
                    let slash = usize::from(end >= 2 && text[end - 2] == b'/');
                    let at = end - 1 - slash;
                    text.splice(at..at, random.pick(PIECES).bytes());
                }
            }
        }
        // Put another value between two quotes.
        _ => {
            let values = quoted(text);
            if !values.is_empty() {
                let (start, end) = *random.pick(&values);
                text.splice(start..end, random.pick(VALUES).bytes());
            }
        }
    }
}

/// A manifest-shaped text made of random pieces.
fn pieces(random: &mut Random) -> Vec<u8> {
    let mut text = b"<MPD mediaPresentationDuration='PT9S'><Period><AdaptationSet>".to_vec();
    for _ in 0..random.below(20) {
        text.extend(random.pick(PIECES).bytes());
    }
    if random.below(3) != 0 {
        text.extend(b"</AdaptationSet></Period></MPD>");
    }
    text
}

fn sidx_seeds() -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for version in [0_u8, 1] {
        for count in [1_u16, 3, 12] {
            let mut bytes = vec![version, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0x30, 0];
            bytes.resize(bytes.len() + if version == 0 { 8 } else { 16 }, 0);
            bytes.extend([0, 0]);
            bytes.extend(count.to_be_bytes());
            for piece in 0..u32::from(count) {
                bytes.extend((1000 + piece).to_be_bytes());
                bytes.extend(4000_u32.to_be_bytes());
                bytes.extend([0x90, 0, 0, 0]);
            }
            let mut whole = (bytes.len() as u32 + 8).to_be_bytes().to_vec();
            whole.extend(b"sidx");
            whole.extend(bytes);
            seeds.push([b"\0\0\0\x0cstypmsdh".to_vec(), whole.clone()].concat());
            seeds.push(whole);
        }
    }
    seeds
}

fn mutate_sidx(bytes: &mut Vec<u8>, random: &mut Random) {
    let at = random.below(bytes.len());
    match random.below(5) {
        0 if !bytes.is_empty() => bytes[at] = random.next() as u8,
        1 if !bytes.is_empty() => bytes[at] ^= 1 << random.below(8),
        2 => {
            let end = (at + 4).min(bytes.len());
            let fill = *random.pick(&[0, 0xff, 0x7f, 1]);
            bytes[at..end].fill(fill);
        }
        3 => bytes.truncate(at),
        _ => {
            let new = random.next().to_be_bytes();
            bytes.splice(at..at, new);
        }
    }
}

/// Reads one manifest and walks everything the result offers, so the
/// accessors are held to the same rule as the parser.
fn exercise(input: &[u8], index: &SegmentIndex, random: &mut Random) -> Result<(), DashError> {
    let text = String::from_utf8_lossy(input);
    let address = Url::parse(random.pick(ADDRESSES)).unwrap();
    let limits = match random.below(6) {
        0 => Limits {
            max_segments: random.below(8),
            max_entries: random.below(8),
            max_elements: random.below(40),
            max_attributes: random.below(60),
            max_depth: random.below(8),
            max_attribute_bytes: random.below(80),
            max_resolved_bytes: random.below(400) as u64,
        },
        // Nothing may depend on the limits for its arithmetic.
        1 => Limits {
            max_segments: usize::MAX,
            max_entries: usize::MAX,
            max_elements: usize::MAX,
            max_attributes: usize::MAX,
            max_depth: usize::MAX,
            max_attribute_bytes: usize::MAX,
            max_resolved_bytes: u64::MAX,
        },
        _ => Limits::default(),
    };
    let alone = protection(&text);
    let manifest = parse_with(&text, &address, &limits)?;
    if let Ok(alone) = alone {
        // Elsewhere in the text there may be more, but never less.
        assert!(alone.is_drm() || !manifest.protection().is_drm());
    }
    for set in manifest
        .periods
        .iter()
        .flat_map(|period| &period.adaptation_sets)
    {
        let _ = set.protection();
        for encoding in &set.representations {
            if let Addressing::SegmentBase(base) = &encoding.addressing
                && let Ok(segments) = base.segments(index)
            {
                assert_eq!(segments.count(), index.references.len());
            }
            let Ok(segments) = encoding.segments() else {
                continue;
            };
            let _ = segments.initialization();
            let promised = segments.len();
            assert_eq!(encoding.addressing.segment_count(), Some(promised as u64));
            assert!(promised <= limits.max_segments.max(1));
            let listed = segments.take(50).filter(|segment| segment.is_ok()).count();
            assert!(listed <= promised);
        }
    }
    let _ = format!("{manifest:?}");
    Ok(())
}

/// Runs `work` and fails with the input when it panics.
fn guarded<T>(input: &[u8], work: impl FnOnce() -> T + std::panic::UnwindSafe) -> T {
    std::panic::catch_unwind(work).unwrap_or_else(|_| {
        panic!(
            "this input made the parser panic:\n{}",
            input.escape_ascii()
        )
    })
}

#[test]
fn nothing_makes_the_manifest_parser_panic() {
    let index = read_sidx(&sidx_seeds()[3], 30).unwrap();
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let (mut inputs, mut read, mut refused) = (0, 0, 0);
    let mut try_one = |input: Vec<u8>| {
        inputs += 1;
        // Its own generator, so an input behaves the same on every run.
        let seed = 0x51ed_270b_0000_0001 + inputs;
        match guarded(&input, || exercise(&input, &index, &mut Random(seed))) {
            Ok(()) => read += 1,
            Err(error) => {
                // Every refusal can be shown to a person.
                assert!(!error.to_string().is_empty());
                refused += 1;
            }
        }
    };

    // Every seed as it is, and cut off at every length.
    for seed in SEEDS {
        for length in 0..=seed.len() {
            try_one(seed.as_bytes()[..length].to_vec());
        }
    }
    for _ in 0..90_000 {
        let mut text = random.pick(SEEDS).as_bytes().to_vec();
        for _ in 0..=random.below(5) {
            mutate(&mut text, &mut random);
        }
        try_one(text);
    }
    for _ in 0..15_000 {
        try_one(pieces(&mut random));
    }

    println!("{inputs} manifests: {read} read, {refused} refused");
    assert!(inputs >= 100_000, "{inputs} inputs");
    // The inputs must be worth something: plenty still parse, and plenty
    // are refused.
    assert!(read > 10_000, "only {read} inputs were read");
    assert!(refused > 10_000, "only {refused} inputs were refused");
}

#[test]
fn nothing_makes_the_index_reader_panic() {
    let seeds = sidx_seeds();
    let mut random = Random(0x0dd0_5eed_1234_5678);
    let (mut read, mut refused) = (0, 0);
    for _ in 0..100_000 {
        let mut bytes = random.pick(&seeds).clone();
        for _ in 0..=random.below(4) {
            mutate_sidx(&mut bytes, &mut random);
        }
        let offset = *random.pick(&[0, 820, u64::MAX - 200, u64::MAX]);
        match guarded(&bytes, || read_sidx(&bytes, offset)) {
            Ok(index) => {
                read += 1;
                // What is read hangs together, damaged or not.
                let mut pieces = index.references.iter().map(|piece| piece.range);
                let first = pieces.next().unwrap();
                assert!(first.offset > offset);
                pieces.fold(first, |before, piece| {
                    assert_eq!(piece.offset, before.end());
                    assert!(piece.length > 0);
                    piece
                });
            }
            Err(error) => {
                assert!(!error.to_string().is_empty());
                refused += 1;
            }
        }
    }
    println!("100000 indexes: {read} read, {refused} refused");
    assert!(read > 10_000, "only {read} inputs were read");
    assert!(refused > 10_000, "only {refused} inputs were refused");
}

#[test]
fn one_very_long_stretch_of_anything_is_survived() {
    let address = Url::parse(ADDRESSES[0]).unwrap();
    for piece in PIECES
        .iter()
        .chain(VALUES)
        .filter(|piece| !piece.is_empty())
    {
        let long = piece.repeat(100_000 / piece.len());
        for text in [
            long.clone(),
            format!("<MPD>{long}"),
            format!("<MPD><Period>{long}</Period></MPD>"),
            format!("<MPD {long}/>"),
            format!("<MPD a=\"{long}\"><Period/></MPD>"),
        ] {
            let _ = parse_with(&text, &address, &Limits::default());
        }
    }
}
