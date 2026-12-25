//! Two files that should hold the same media, and whether they do.
//!
//! What a player would do differently with the two is a [`Difference`]. What
//! differs and changes nothing for a player is [`Allowed`], and it is
//! reported too, with the reason, so that nobody has to guess whether it was
//! seen.

use std::{collections::BTreeSet, fmt, io};

use crate::probe::{Kind, Reading, Sample, Track};

/// How far apart, in seconds, two times of the same sample may be.
///
/// An edit list counts in the clock of the whole file, which is a thousandth
/// of a second in the MP4 files of both backends, and so does every time in
/// Matroska. Each file may be off by one such step, in its own direction. The
/// rest is what is lost by printing millionths.
pub const NEAR: f64 = 0.002_01;

/// How many frames an output may begin after zero, all tracks together.
///
/// A picture is held back by up to two frames while those it leans on are
/// decoded, and an encoder of AAC begins with a packet or two of silence. One
/// writer hides that with an edit list and another shows it. More than that is
/// time in which a player shows nothing.
const FRAMES: f64 = 2.0;

/// One of the two files, with the name it has in a message.
#[derive(Debug, Clone, Copy)]
pub struct Side<'a> {
    pub name: &'a str,
    pub reading: &'a Reading,
    /// Whether this is no file anyone wrote, but what one should be, put
    /// together from its inputs.
    pub wanted: bool,
}

impl<'a> Side<'a> {
    /// A file that was written.
    pub fn new(name: &'a str, reading: &'a Reading) -> Self {
        Self {
            name,
            reading,
            wanted: false,
        }
    }

    /// What a file should be. It may begin at any time: a piece out of the
    /// middle of a broadcast has hours on its clock.
    pub fn wanted(name: &'a str, reading: &'a Reading) -> Self {
        Self {
            wanted: true,
            ..Self::new(name, reading)
        }
    }

    /// How late it may begin.
    fn slack(self) -> f64 {
        FRAMES * frame(self.reading).unwrap_or(0.0) + NEAR
    }
}

/// How long a frame lasts: one of the picture, or of the sound when there is
/// no picture.
fn frame(reading: &Reading) -> Option<f64> {
    let picture = reading.first(Kind::Video);
    picture.or(reading.first(Kind::Audio))?.frame()
}

/// What the samples of the two have in common when all is well.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Samples {
    /// Every byte: they were copied.
    #[default]
    Same,
    /// Every byte of the media, in a wrapping that depends on the container:
    /// start codes or lengths before each part of a picture, with or without
    /// the decoder settings repeated in it, a header before each frame of
    /// AAC or none.
    Wrapped,
    /// Nothing but what they sound like: two encoders wrote them.
    Encoded,
}

/// What a difference is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum About {
    /// The number of tracks.
    Tracks,
    /// The kind of a track, or its codec.
    Codec,
    /// The four letters an MP4 has for the codec. Some players go by them.
    Entry,
    /// What a decoder is told before the first sample.
    Settings,
    /// The size of the picture, how it is turned, the shape of its pixels, the
    /// colours, the channels of the sound.
    Looks,
    Language,
    /// The number of samples.
    Count,
    /// The bytes of a sample.
    Bytes,
    /// What the subtitles say.
    Words,
    /// Where playing can begin.
    Keys,
    /// Which samples are decoded and not shown.
    Hidden,
    /// When samples are shown, measured from the first of their track.
    Times,
    /// The distance between the tracks.
    Sync,
    /// Where the file begins, all tracks together.
    Start,
    /// How long the file plays.
    Length,
    /// Title, artist and so on.
    Tags,
    /// What the backend says it wrote.
    Report,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    pub about: About,
    pub text: String,
}

/// What may differ between two files that play alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Allowed {
    /// The outermost boxes of an MP4.
    Boxes,
    /// How the samples of the tracks take turns in the file.
    Turns,
    /// The unit a track's times are counted in.
    Clock,
    /// All tracks start later by the same amount, and no output begins later
    /// than [`FRAMES`] after zero.
    Start,
    /// Times within [`NEAR`].
    Rounding,
    /// The label of a track.
    Handler,
    /// Parameter sets and access unit delimiters inside the samples.
    Headers,
}

impl Allowed {
    pub fn what(self) -> &'static str {
        match self {
            Self::Boxes => "the boxes of the file",
            Self::Turns => "how picture and sound take turns in the file",
            Self::Clock => "the unit times are counted in",
            Self::Start => "where the file starts",
            Self::Rounding => "the last thousandth of a second",
            Self::Handler => "the label of a track",
            Self::Headers => "decoder settings repeated in the samples",
        }
    }

    pub fn reason(self) -> &'static str {
        match self {
            Self::Boxes => {
                "a player finds them by name, in whatever order they lie and with free space \
                 between them"
            }
            Self::Turns => {
                "the index says where each sample is and when it is shown; its neighbours in the \
                 file do not matter"
            }
            Self::Clock => "each writer picks its own; what is compared is seconds",
            Self::Start => {
                "an input may be from the middle of a stream, and one writer hides what lies \
                 before zero where another moves all tracks up; an output has to begin within two \
                 frames of zero, and the distance between the tracks is compared"
            }
            Self::Rounding => {
                "an edit list counts in thousandths, and each writer rounds in its own way"
            }
            Self::Handler => "no player shows it or goes by it",
            Self::Headers => {
                "a broadcast repeats them before pictures; an MP4 has them in its header, and \
                 leaving them in the samples as well does no harm"
            }
        }
    }
}

/// What came of a comparison.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparison {
    pub differences: Vec<Difference>,
    /// Each once, with an example.
    pub allowed: Vec<(Allowed, String)>,
}

impl Comparison {
    pub fn same(&self) -> bool {
        self.differences.is_empty()
    }

    fn differ(&mut self, about: About, text: String) {
        self.differences.push(Difference { about, text });
    }

    fn allow(&mut self, what: Allowed, example: String) {
        if !self.allowed.iter().any(|(seen, _)| *seen == what) {
            self.allowed.push((what, example));
        }
    }
}

impl fmt::Display for Comparison {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let texts: Vec<&str> = self.differences.iter().map(|d| d.text.as_str()).collect();
        f.write_str(&texts.join("; "))
    }
}

/// Lays two files side by side.
///
/// A side can also be what an output should be, put together from the inputs.
/// What such a side does not know, the samples of a track that is made new,
/// is not compared.
pub fn compare(a: Side<'_>, b: Side<'_>, samples: Samples) -> io::Result<Comparison> {
    let mut found = Comparison::default();
    let (left, right) = (&a.reading.tracks, &b.reading.tracks);
    if left.len() != right.len() {
        let codecs = |tracks: &[Track]| {
            let codecs: Vec<&str> = tracks.iter().map(|track| track.codec.as_str()).collect();
            format!("{} ({})", tracks.len(), codecs.join(", "))
        };
        found.differ(
            About::Tracks,
            format!(
                "tracks: {} in {}, {} in {}",
                codecs(left),
                a.name,
                codecs(right),
                b.name
            ),
        );
    }

    let mut starts = Vec::new();
    for (index, pair) in left.iter().zip(right).enumerate() {
        let track = Pair {
            name: name(pair.0, index),
            a,
            b,
            tracks: pair,
        };
        if !track.describe(&mut found) {
            continue;
        }
        if let Some(start) = track.samples(samples, &mut found)? {
            starts.push((track, start));
        }
    }
    sync(&starts, a, b, &mut found);
    start(starts.first().map_or(0.0, |(_, by)| *by), a, b, &mut found);
    length(a, b, samples, &mut found);
    tags(a, b, &mut found);
    layout(a, b, &mut found);
    Ok(found)
}

fn name(track: &Track, index: usize) -> String {
    match track.kind {
        Kind::Video => "the picture".into(),
        Kind::Audio => "the sound".into(),
        Kind::Subtitle => "the subtitle track".into(),
        Kind::Cover => "the cover".into(),
        Kind::Other => format!("track {index}"),
    }
}

/// The same track of both files.
struct Pair<'a> {
    name: String,
    a: Side<'a>,
    b: Side<'a>,
    tracks: (&'a Track, &'a Track),
}

impl Pair<'_> {
    /// Everything but the samples. False when these are not two of a kind, so
    /// that there is nothing more to compare.
    fn describe(&self, found: &mut Comparison) -> bool {
        let (left, right) = self.tracks;
        let both = |what: &str, left: &str, right: &str| {
            format!(
                "{}: {what} {left} in {}, {right} in {}",
                self.name, self.a.name, self.b.name
            )
        };
        if (left.kind, &left.codec) != (right.kind, &right.codec) {
            let kind = |track: &Track| format!("{:?} {}", track.kind, track.codec).to_lowercase();
            found.differ(About::Codec, both("it is", &kind(left), &kind(right)));
            return false;
        }
        if let (Some(ours), Some(theirs)) = (&left.entry, &right.entry)
            && ours != theirs
        {
            found.differ(About::Entry, both("it is", ours, theirs));
        }
        if let (Some(ours), Some(theirs)) = (&left.settings, &right.settings)
            && ours != theirs
        {
            found.differ(
                About::Settings,
                both("the decoder's settings are", ours, theirs),
            );
        }
        let none = "none".to_owned();
        let keys: BTreeSet<&String> = left.looks.keys().chain(right.looks.keys()).collect();
        for key in keys {
            let (ours, theirs) = (left.looks.get(key), right.looks.get(key));
            if ours != theirs {
                let (ours, theirs) = (ours.unwrap_or(&none), theirs.unwrap_or(&none));
                found.differ(About::Looks, both(&key.replace('_', " "), ours, theirs));
            }
        }
        if left.language != right.language {
            let language = |track: &Track| track.language.clone().unwrap_or(none.clone());
            found.differ(
                About::Language,
                both("the language is", &language(left), &language(right)),
            );
        }
        if left.samples.is_some() && right.samples.is_some() {
            if left.clock != right.clock {
                found.allow(Allowed::Clock, both("in", &left.clock, &right.clock));
            }
            if let (Some(ours), Some(theirs)) = (&left.handler, &right.handler)
                && ours != theirs
            {
                found.allow(Allowed::Handler, both("called", ours, theirs));
            }
        }
        true
    }

    /// Every sample. Returns how much later the track starts on the left.
    fn samples(&self, rule: Samples, found: &mut Comparison) -> io::Result<Option<f64>> {
        let (track, other) = self.tracks;
        let (Some(left), Some(right)) = (&track.samples, &other.samples) else {
            return Ok(None);
        };
        if track.kind == Kind::Subtitle {
            return Ok(self.cues(found));
        }
        // A cover is copied whatever is done to the sound.
        if rule == Samples::Encoded && track.kind != Kind::Cover {
            return Ok(None);
        }

        let mut steps = {
            let ours: Vec<&str> = left.iter().map(|sample| sample.hash.as_str()).collect();
            let theirs: Vec<&str> = right.iter().map(|sample| sample.hash.as_str()).collect();
            line_up(&ours, &theirs)
        };
        let all_same = |steps: &[Step]| steps.iter().all(|step| matches!(step, Step::Same(..)));
        if rule == Samples::Wrapped && !all_same(&steps) {
            let (ours, one) = content(self.a.reading, track, left)?;
            let (theirs, two) = content(self.b.reading, other, right)?;
            steps = line_up(&ours, &theirs);
            if (one || two) && all_same(&steps) {
                let some = |yes| if yes { "some" } else { "none" };
                let example = format!(
                    "{}: {} in {}, {} in {}",
                    self.name,
                    some(one),
                    self.a.name,
                    some(two),
                    self.b.name
                );
                found.allow(Allowed::Headers, example);
            }
        }

        // Numbered from one, as people count.
        let are = |numbers: &[usize]| match numbers {
            [one] => format!("sample {} is", one + 1),
            [first, ..] => format!("{} samples from number {} on are", numbers.len(), first + 1),
            [] => String::new(),
        };
        let filter = |pick: fn(&Step) -> Option<usize>| -> Vec<usize> {
            steps.iter().filter_map(pick).collect()
        };
        let not_there = |missing: Vec<usize>, has: Side<'_>, has_not: Side<'_>| {
            (!missing.is_empty()).then(|| {
                format!(
                    "{}: {} in {} and not in {}",
                    self.name,
                    are(&missing),
                    has.name,
                    has_not.name
                )
            })
        };
        let only_a = filter(|step| match step {
            Step::OnlyA(n) => Some(*n),
            _ => None,
        });
        let only_b = filter(|step| match step {
            Step::OnlyB(n) => Some(*n),
            _ => None,
        });
        for text in [
            not_there(only_a, self.a, self.b),
            not_there(only_b, self.b, self.a),
        ]
        .into_iter()
        .flatten()
        {
            found.differ(About::Count, text);
        }
        let changed = filter(|step| match step {
            Step::Changed(n, _) => Some(*n),
            _ => None,
        });
        if !changed.is_empty() {
            let text = format!(
                "{}: {} not the same bytes in {} and in {}",
                self.name,
                are(&changed),
                self.a.name,
                self.b.name
            );
            found.differ(About::Bytes, text);
        }

        let pairs: Vec<(usize, usize)> = steps
            .iter()
            .filter_map(|step| match step {
                Step::Same(n, m) | Step::Changed(n, m) => Some((*n, *m)),
                _ => None,
            })
            .collect();
        for (about, what, is) in [
            (
                About::Keys,
                "where playing can begin",
                (|sample| sample.key) as fn(&Sample) -> bool,
            ),
            (About::Hidden, "hidden", |sample| sample.hidden),
        ] {
            let odd: Vec<(usize, bool)> = pairs
                .iter()
                .filter(|(n, m)| is(&left[*n]) != is(&right[*m]))
                .map(|(n, _)| (*n, is(&left[*n])))
                .collect();
            if let Some((_, in_a)) = odd.first() {
                let (yes, no) = if *in_a {
                    (self.a, self.b)
                } else {
                    (self.b, self.a)
                };
                let odd: Vec<usize> = odd.iter().map(|(n, _)| *n).collect();
                let text = format!(
                    "{}: {} {what} in {} and not in {}",
                    self.name,
                    are(&odd),
                    yes.name,
                    no.name
                );
                found.differ(about, text);
            }
        }

        // The track is lined up by the first sample both have, and every
        // other one has to keep its distance from that.
        let apart: Vec<(usize, f64)> = pairs
            .iter()
            .filter_map(|(n, m)| Some((*n, left[*n].at? - right[*m].at?)))
            .collect();
        let Some((_, start)) = apart.first().copied() else {
            return Ok(None);
        };
        let drift: Vec<(usize, f64)> = apart
            .into_iter()
            .map(|(n, apart)| (n, apart - start))
            .collect();
        let off: Vec<(usize, f64)> = drift
            .iter()
            .copied()
            .filter(|(_, by)| by.abs() > NEAR)
            .collect();
        if let Some((_, by)) = off.first() {
            let odd: Vec<usize> = off.iter().map(|(n, _)| *n).collect();
            let text = format!(
                "{}: {} shown {} in {} than in {}",
                self.name,
                are(&odd),
                later(*by),
                self.a.name,
                self.b.name
            );
            found.differ(About::Times, text);
        } else if let Some((n, by)) = drift.iter().find(|(_, by)| by.abs() > PRINTED) {
            let text = format!("{}: {} {}", self.name, are(&[*n]), later(*by));
            found.allow(Allowed::Rounding, text);
        }
        Ok(Some(start))
    }

    /// Every cue of a subtitle track: what it says, when it is shown and for
    /// how long. Each container wraps the words in its own way, so the bytes
    /// are no measure. Returns how much later the first is on the left.
    fn cues(&self, found: &mut Comparison) -> Option<f64> {
        let (left, right) = (cues(self.tracks.0), cues(self.tracks.1));
        let words =
            |cues: &[Cue]| -> Vec<String> { cues.iter().map(|cue| cue.words.clone()).collect() };
        let (ours, theirs) = (words(&left), words(&right));
        if ours != theirs {
            let text = format!(
                "{}: it says {ours:?} in {}, {theirs:?} in {}",
                self.name, self.a.name, self.b.name
            );
            found.differ(About::Words, text);
        }
        let start = left.first()?.at - right.first()?.at;
        let off = left.iter().zip(&right).enumerate().find(|(_, (a, b))| {
            (a.at - b.at - start).abs() > NEAR || (a.lasts - b.lasts).abs() > NEAR
        });
        if let Some((n, (a, b))) = off {
            let text = format!(
                "{}: cue {} is shown at {:.3} s for {:.3} s in {}, at {:.3} s for {:.3} s in {}",
                self.name,
                n + 1,
                a.at,
                a.lasts,
                self.a.name,
                b.at,
                b.lasts,
                self.b.name
            );
            found.differ(About::Times, text);
        }
        Some(start)
    }
}

/// One subtitle, and when it is shown.
struct Cue {
    words: String,
    at: f64,
    lasts: f64,
}

/// The subtitles of a track. An MP4 has a sample without words for the time
/// between two cues. A cue without a time is never shown, and so it is none.
fn cues(track: &Track) -> Vec<Cue> {
    let samples = track.samples.iter().flatten();
    samples
        .filter_map(|sample| {
            let words = String::from_utf8_lossy(&sample.data).trim().to_owned();
            let (at, lasts) = (sample.at?, sample.lasts?);
            (!words.is_empty()).then_some(Cue { words, at, lasts })
        })
        .collect()
}

/// More than printing millionths of a second can make, and the least that
/// shows in a message.
const PRINTED: f64 = 0.000_05;

fn later(by: f64) -> String {
    let word = if by > 0.0 { "later" } else { "earlier" };
    format!("{:.4} s {word}", by.abs())
}

/// Whether the tracks keep their distance from each other.
fn sync(starts: &[(Pair<'_>, f64)], a: Side<'_>, b: Side<'_>, found: &mut Comparison) {
    let mut starts = starts
        .iter()
        .filter(|(track, _)| track.tracks.0.kind != Kind::Cover);
    let Some((first, start)) = starts.next() else {
        return;
    };
    for (track, other) in starts {
        let by = other - start;
        if by.abs() > NEAR {
            let text = format!(
                "{} is {} against {} in {} than in {}",
                track.name,
                later(by),
                first.name,
                a.name,
                b.name
            );
            found.differ(About::Sync, text);
        } else if by.abs() > PRINTED {
            let text = format!("{} is {} against {}", track.name, later(by), first.name);
            found.allow(Allowed::Rounding, text);
        }
    }
}

/// Where the two begin, when the first track is later on the left by this.
///
/// Against what it should be, an output is judged by itself: whatever its
/// inputs have on their clocks, it has to begin at about zero. ffprobe's
/// length does not tell, since it leaves out what comes before the first
/// sample.
fn start(by: f64, a: Side<'_>, b: Side<'_>, found: &mut Comparison) {
    if a.wanted || b.wanted {
        for side in [a, b].into_iter().filter(|side| !side.wanted) {
            let begins = side.reading.begins().unwrap_or(0.0);
            if begins > side.slack() {
                let text = format!("{} begins with {begins:.3} s of nothing", side.name);
                return found.differ(About::Start, text);
            }
        }
    } else if by.abs() > a.slack().max(b.slack()) {
        let text = format!(
            "all of it is {} in {} than in {}",
            later(by),
            a.name,
            b.name
        );
        return found.differ(About::Start, text);
    }
    if by.abs() > NEAR {
        let text = format!("{} in {} than in {}", later(by), a.name, b.name);
        found.allow(Allowed::Start, text);
    }
}

/// Whether both play for as long, within one frame.
fn length(a: Side<'_>, b: Side<'_>, samples: Samples, found: &mut Comparison) {
    let (Some(left), Some(right)) = (a.reading.length, b.reading.length) else {
        return;
    };
    let Some(frame) = frame(a.reading).or_else(|| frame(b.reading)) else {
        return;
    };
    // An encoder begins with some silence and fills its last frame up. MP3
    // needs the most: 1105 samples before the sound, which is two frames.
    let frames = if samples == Samples::Encoded {
        3.0
    } else {
        1.0
    };
    if (left - right).abs() > frame * frames + PRINTED {
        let text = format!(
            "it plays for {left:.3} s in {}, {right:.3} s in {}",
            a.name, b.name
        );
        found.differ(About::Length, text);
    }
}

/// The tags an operation can set, when either side has them.
const TAGS: [&str; 5] = ["title", "artist", "album", "date", "comment"];

fn tags(a: Side<'_>, b: Side<'_>, found: &mut Comparison) {
    for tag in TAGS {
        let (left, right) = (a.reading.tags.get(tag), b.reading.tags.get(tag));
        if left != right {
            let text = |value: Option<&String>| value.map_or("none".into(), |v| format!("{v:?}"));
            let text = format!(
                "the {tag} is {} in {}, {} in {}",
                text(left),
                a.name,
                text(right),
                b.name
            );
            found.differ(About::Tags, text);
        }
    }
}

/// How the files are put together, which changes nothing for a player.
fn layout(a: Side<'_>, b: Side<'_>, found: &mut Comparison) {
    let (left, right) = (a.reading, b.reading);
    if !left.boxes.is_empty() && !right.boxes.is_empty() && left.boxes != right.boxes {
        let text = format!(
            "{} in {}, {} in {}",
            left.boxes.join(" "),
            a.name,
            right.boxes.join(" "),
            b.name
        );
        found.allow(Allowed::Boxes, text);
    }
    if left.order.len() == right.order.len() && left.order != right.order {
        let turns = |order: &[usize]| 1 + order.windows(2).filter(|w| w[0] != w[1]).count();
        let text = format!(
            "{} runs in {}, {} in {}",
            turns(&left.order),
            a.name,
            turns(&right.order),
            b.name
        );
        found.allow(Allowed::Turns, text);
    }
}

/// One step through two lists of samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Same(usize, usize),
    /// In the same place, and not the same.
    Changed(usize, usize),
    OnlyA(usize),
    OnlyB(usize),
}

/// Finds which samples belong together, so that one that is missing does not
/// make all that follow look changed.
fn line_up<T: PartialEq>(a: &[T], b: &[T]) -> Vec<Step> {
    let mut steps = Vec::with_capacity(a.len().max(b.len()));
    let (mut n, mut m) = (0, 0);
    while n < a.len() && m < b.len() {
        if a[n] == b[m] {
            steps.push(Step::Same(n, m));
            (n, m) = (n + 1, m + 1);
            continue;
        }
        // How many have to be passed over until the lists meet again.
        let in_a = a[n..].iter().position(|sample| *sample == b[m]);
        let in_b = b[m..].iter().position(|sample| *sample == a[n]);
        match (in_a, in_b) {
            (Some(skip), other) if other.is_none_or(|other| skip <= other) => {
                steps.extend((n..n + skip).map(Step::OnlyA));
                n += skip;
            }
            (_, Some(skip)) => {
                steps.extend((m..m + skip).map(Step::OnlyB));
                m += skip;
            }
            _ => {
                steps.push(Step::Changed(n, m));
                (n, m) = (n + 1, m + 1);
            }
        }
    }
    steps.extend((n..a.len()).map(Step::OnlyA));
    steps.extend((m..b.len()).map(Step::OnlyB));
    steps
}

/// The media in each sample, without what the container adds to it, and
/// whether decoder settings were among it.
///
/// - Raw AAC has a header before every frame, where MP4 has none.
/// - H.264 and HEVC come out of a broadcast with parameter sets and access
///   unit delimiters among the pictures. MP4 keeps the first in its header
///   and has no use for the second, so a writer may take them out or not.
fn content(
    reading: &Reading,
    track: &Track,
    samples: &[Sample],
) -> io::Result<(Vec<Vec<u8>>, bool)> {
    let mut samples: Vec<Vec<u8>> = samples.iter().map(|sample| sample.data.clone()).collect();
    let mut settings = false;
    for sample in &mut samples {
        match track.codec.as_str() {
            // The header says itself whether a checksum follows it.
            "aac" if reading.format == "aac" && sample.len() > 9 => {
                let header = if sample[1] & 1 == 1 { 7 } else { 9 };
                sample.drain(..header);
            }
            "h264" | "hevc" => {
                let (units, some) = pictures(sample, track.codec == "hevc")?;
                settings |= some;
                *sample = units;
            }
            _ => {}
        }
    }
    Ok((samples, settings))
}

/// The units of a sample in an MP4 that are not settings, each behind its
/// length as before, and whether there were any that are.
fn pictures(sample: &[u8], hevc: bool) -> io::Result<(Vec<u8>, bool)> {
    let mut kept = Vec::with_capacity(sample.len());
    let mut settings = false;
    let mut rest = sample;
    while let Some((length, units)) = rest.split_first_chunk::<4>() {
        let size = u32::from_be_bytes(*length) as usize;
        let unit = units
            .get(..size)
            .ok_or_else(|| io::Error::other("a unit that is longer than its sample"))?;
        let is_setting = match unit.first() {
            // Video, sequence and picture parameter sets; the delimiter.
            Some(head) if hevc => matches!((head >> 1) & 0x3f, 32..=35),
            // Sequence and picture parameter sets; the delimiter.
            Some(head) => matches!(head & 0x1f, 7..=9),
            None => false,
        };
        if is_setting {
            settings = true;
        } else {
            kept.extend(length);
            kept.extend(unit);
        }
        rest = &units[size..];
    }
    Ok((kept, settings))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f64 = 0.04;
    const PACKET: f64 = 0.02;

    /// Samples one after the other, each with bytes of its own.
    fn samples(name: &str, count: usize, lasts: f64) -> Option<Vec<Sample>> {
        let sample = |n: usize| Sample {
            data: vec![],
            hash: format!("{name}{n}"),
            size: 100,
            place: None,
            at: Some(n as f64 * lasts),
            lasts: Some(lasts),
            key: n.is_multiple_of(12),
            hidden: false,
        };
        Some((0..count).map(sample).collect())
    }

    /// One second of picture and sound.
    fn movie() -> Reading {
        let mut picture = Track::made(Kind::Video, "h264");
        picture.samples = samples("v", 25, FRAME);
        picture.entry = Some("avc1".into());
        picture.clock = "1/12800".into();
        picture.settings = Some("avcC".into());
        let mut sound = Track::made(Kind::Audio, "aac");
        sound.samples = samples("a", 50, PACKET);
        sound.entry = Some("mp4a".into());
        sound.clock = "1/48000".into();
        Reading {
            format: "mov,mp4,m4a,3gp,3g2,mj2".into(),
            length: Some(1.0),
            tracks: vec![picture, sound],
            boxes: ["ftyp", "mdat", "moov"].map(String::from).into(),
            order: (0..75).map(|n| usize::from(n >= 25)).collect(),
            ..Reading::default()
        }
    }

    fn of(reading: &mut Reading, track: usize) -> &mut Vec<Sample> {
        reading.tracks[track].samples.as_mut().expect("samples")
    }

    fn against(changed: &Reading, rule: Samples) -> Comparison {
        let whole = movie();
        compare(Side::new("one", &whole), Side::new("two", changed), rule).expect("compared")
    }

    /// What is found when one of two equal files is changed.
    fn found(change: impl Fn(&mut Reading)) -> Vec<(About, String)> {
        let mut changed = movie();
        change(&mut changed);
        against(&changed, Samples::Same)
            .differences
            .into_iter()
            .map(|difference| (difference.about, difference.text))
            .collect()
    }

    #[track_caller]
    fn one(change: impl Fn(&mut Reading), about: About, text: &str) {
        assert_eq!(found(change), [(about, text.to_owned())]);
    }

    /// What is seen and let pass.
    #[track_caller]
    fn let_pass(change: impl Fn(&mut Reading), what: Allowed) {
        let mut changed = movie();
        change(&mut changed);
        let comparison = against(&changed, Samples::Same);
        assert!(comparison.same(), "{comparison}");
        let allowed: Vec<Allowed> = comparison.allowed.iter().map(|(what, _)| *what).collect();
        assert_eq!(allowed, [what], "{comparison:?}");
    }

    #[test]
    fn a_file_is_the_same_as_itself() {
        let comparison = against(&movie(), Samples::Same);
        assert_eq!(comparison, Comparison::default());
    }

    #[test]
    fn one_changed_sample_is_found() {
        one(
            |file| of(file, 0)[7].hash = "other".into(),
            About::Bytes,
            "the picture: sample 8 is not the same bytes in one and in two",
        );
        one(
            |file| of(file, 1)[49].hash = "other".into(),
            About::Bytes,
            "the sound: sample 50 is not the same bytes in one and in two",
        );
    }

    #[test]
    fn one_dropped_sample_is_found_wherever_it_was() {
        for (n, track, name) in [(0, 1, "sound"), (9, 0, "picture"), (24, 0, "picture")] {
            one(
                |file| {
                    of(file, track).remove(n);
                },
                About::Count,
                &format!("the {name}: sample {} is in one and not in two", n + 1),
            );
        }
        // And one too many.
        one(
            |file| {
                let twice = of(file, 0)[3].clone();
                of(file, 0).insert(4, twice);
            },
            About::Count,
            "the picture: sample 5 is in two and not in one",
        );
    }

    #[test]
    fn a_dropped_sample_does_not_hide_a_changed_one() {
        let found = found(|file| {
            of(file, 0).remove(3);
            of(file, 0)[10].hash = "other".into();
        });
        let about: Vec<About> = found.iter().map(|(about, _)| *about).collect();
        assert_eq!(about, [About::Count, About::Bytes]);
        assert!(found[1].1.contains("sample 12 "), "{found:?}");
    }

    #[test]
    fn sound_moved_against_the_picture_is_found() {
        let moved = |by: f64| {
            move |file: &mut Reading| {
                for sample in of(file, 1) {
                    sample.at = sample.at.map(|at| at + by);
                }
            }
        };
        one(
            moved(0.1),
            About::Sync,
            "the sound is 0.1000 s earlier against the picture in one than in two",
        );
        one(
            moved(-0.01),
            About::Sync,
            "the sound is 0.0100 s later against the picture in one than in two",
        );
        let_pass(moved(0.001), Allowed::Rounding);
    }

    /// All of it later.
    fn moved(by: f64) -> Reading {
        let mut file = movie();
        let tracks = file.tracks.iter_mut().flat_map(|t| &mut t.samples);
        for sample in tracks.flatten() {
            sample.at = sample.at.map(|at| at + by);
        }
        file
    }

    #[test]
    fn two_outputs_begin_within_two_frames_of_each_other() {
        one(
            |file| *file = moved(0.1),
            About::Start,
            "all of it is 0.1000 s earlier in one than in two",
        );
        one(
            |file| *file = moved(3600.0),
            About::Start,
            "all of it is 3600.0000 s earlier in one than in two",
        );
    }

    #[test]
    fn an_output_begins_at_about_zero_whatever_its_inputs_do() {
        let against = |output: &Reading, inputs: &Reading| {
            let (output, inputs) = (Side::new("it", output), Side::wanted("the inputs", inputs));
            compare(output, inputs, Samples::Same).expect("compared")
        };
        // The inputs are from the middle of something, and it begins at zero.
        let found = against(&movie(), &moved(3600.0));
        assert!(found.same(), "{found}");
        assert_eq!(
            found.allowed,
            [(
                Allowed::Start,
                "3600.0000 s earlier in it than in the inputs".into()
            )]
        );
        assert!(against(&moved(0.08), &movie()).same());

        // It kept what they had on their clock, or added to it.
        for inputs in [movie(), moved(10.0), moved(3600.0)] {
            let found = against(&moved(10.0), &inputs);
            assert_eq!(
                found.differences,
                [Difference {
                    about: About::Start,
                    text: "it begins with 10.000 s of nothing".into()
                }]
            );
        }
        assert!(!against(&moved(0.1), &movie()).same());

        // Sound that was encoded again has no samples to compare, and begins
        // somewhere all the same.
        let mut inputs = movie();
        inputs.tracks[1].samples = None;
        let (output, inputs) = (moved(10.0), Side::wanted("the inputs", &inputs));
        let found = compare(Side::new("it", &output), inputs, Samples::Encoded).expect("compared");
        assert_eq!(found.differences.len(), 1, "{found}");
    }

    #[test]
    fn a_sample_shown_at_another_time_is_found() {
        one(
            |file| of(file, 0)[20].at = Some(0.75),
            About::Times,
            "the picture: sample 21 is shown 0.0500 s later in one than in two",
        );
        one(
            |file| {
                for sample in &mut of(file, 1)[30..] {
                    sample.at = sample.at.map(|at| at + 0.5);
                }
            },
            About::Times,
            "the sound: 20 samples from number 31 on are shown 0.5000 s earlier in one than in two",
        );
        let_pass(|file| of(file, 0)[20].at = Some(0.801), Allowed::Rounding);
    }

    #[test]
    fn what_describes_the_tracks_is_compared() {
        one(
            |file| {
                file.tracks.pop();
            },
            About::Tracks,
            "tracks: 2 (h264, aac) in one, 1 (h264) in two",
        );
        one(
            |file| file.tracks[1].codec = "mp3".into(),
            About::Codec,
            "the sound: it is audio aac in one, audio mp3 in two",
        );
        one(
            |file| file.tracks[0].entry = Some("avc3".into()),
            About::Entry,
            "the picture: it is avc1 in one, avc3 in two",
        );
        one(
            |file| file.tracks[0].settings = Some("other".into()),
            About::Settings,
            "the picture: the decoder's settings are avcC in one, other in two",
        );
        one(
            |file| {
                let shape = ("sample_aspect_ratio".into(), "4:3".into());
                file.tracks[0].looks.extend([shape]);
            },
            About::Looks,
            "the picture: sample aspect ratio none in one, 4:3 in two",
        );
        one(
            |file| file.tracks[1].language = Some("fra".into()),
            About::Language,
            "the sound: the language is none in one, fra in two",
        );
        one(
            |file| of(file, 0)[12].key = false,
            About::Keys,
            "the picture: sample 13 is where playing can begin in one and not in two",
        );
        one(
            |file| of(file, 1)[0].hidden = true,
            About::Hidden,
            "the sound: sample 1 is hidden in two and not in one",
        );
        one(
            |file| {
                file.tags.insert("title".into(), "Words".into());
            },
            About::Tags,
            "the title is none in one, \"Words\" in two",
        );
    }

    #[test]
    fn the_length_is_the_same_within_a_frame() {
        one(
            |file| file.length = Some(1.05),
            About::Length,
            "it plays for 1.000 s in one, 1.050 s in two",
        );
        assert_eq!(found(|file| file.length = Some(1.04)), []);
        assert_eq!(found(|file| file.length = Some(0.97)), []);
        // An encoder may need more than that.
        let mut longer = movie();
        longer.length = Some(1.1);
        assert!(against(&longer, Samples::Encoded).same());
        longer.length = Some(1.2);
        assert!(!against(&longer, Samples::Encoded).same());
    }

    #[test]
    fn what_no_player_minds_passes_and_is_named() {
        let_pass(|file| file.boxes.insert(1, "free".into()), Allowed::Boxes);
        let_pass(|file| file.order.reverse(), Allowed::Turns);
        let_pass(
            |file| file.tracks[0].clock = "1/90000".into(),
            Allowed::Clock,
        );
        let_pass(|file| *file = moved(0.08), Allowed::Start);
        for allowed in [
            Allowed::Boxes,
            Allowed::Turns,
            Allowed::Clock,
            Allowed::Start,
            Allowed::Rounding,
            Allowed::Handler,
            Allowed::Headers,
        ] {
            assert!(!allowed.what().is_empty() && !allowed.reason().is_empty());
        }
    }

    #[test]
    fn encoded_sound_is_compared_by_its_length_and_codec_alone() {
        let mut encoded = movie();
        for sample in of(&mut encoded, 1) {
            sample.hash.insert(0, 'x');
        }
        assert!(against(&encoded, Samples::Encoded).same());
        assert!(!against(&encoded, Samples::Same).same());
    }

    /// The movie with cues, each with its words, a time and for how long.
    fn subtitled(cues: &[(&str, f64, f64)]) -> Reading {
        let cue = |(words, at, lasts): &(&str, f64, f64)| Sample {
            data: words.as_bytes().to_vec(),
            hash: String::new(),
            size: words.len(),
            place: None,
            at: Some(*at),
            lasts: Some(*lasts),
            key: true,
            hidden: false,
        };
        let mut track = Track::made(Kind::Subtitle, "mov_text");
        track.samples = Some(cues.iter().map(cue).collect());
        let mut reading = movie();
        reading.tracks.push(track);
        reading
    }

    #[test]
    fn subtitles_are_compared_by_their_words_and_times() {
        // One writer fills the time between two cues and another does not.
        let gaps = [
            ("", 0.0, 0.2),
            ("Hello", 0.2, 0.3),
            ("", 0.5, 0.1),
            ("there", 0.6, 0.2),
        ];
        let against = |cues: &[(&str, f64, f64)]| {
            let (one, two) = (subtitled(&gaps), subtitled(cues));
            let sides = (Side::new("one", &one), Side::new("two", &two));
            let found = compare(sides.0, sides.1, Samples::Same).expect("compared");
            let found = found.differences.into_iter();
            found.map(|d| (d.about, d.text)).collect::<Vec<_>>()
        };
        let hello = ("Hello", 0.2, 0.3);
        assert_eq!(against(&[("Hello\n", 0.2, 0.3), ("there", 0.6, 0.2)]), []);

        for (cues, says) in [
            (&[hello, ("here", 0.6, 0.2)][..], r#"["Hello", "here"]"#),
            (&[hello], r#"["Hello"]"#),
            (&[], "[]"),
        ] {
            let text =
                format!(r#"the subtitle track: it says ["Hello", "there"] in one, {says} in two"#);
            assert_eq!(against(cues), [(About::Words, text)]);
        }
        for (at, lasts) in [(0.7, 0.2), (0.6, 0.1)] {
            let text = format!(
                "the subtitle track: cue 2 is shown at 0.600 s for 0.200 s in one, \
                 at {at:.3} s for {lasts:.3} s in two"
            );
            let cues = [hello, ("there", at, lasts)];
            assert_eq!(against(&cues), [(About::Times, text)]);
        }
        // All of them late, against the picture.
        let text = "the subtitle track is 0.1000 s earlier against the picture in one than in two";
        assert_eq!(
            against(&[("Hello", 0.3, 0.3), ("there", 0.7, 0.2)]),
            [(About::Sync, text.into())]
        );
        // One that is never shown.
        let mut two = subtitled(&[hello, ("there", 0.6, 0.2)]);
        of(&mut two, 2)[1].at = None;
        let one = subtitled(&gaps);
        let sides = (Side::new("one", &one), Side::new("two", &two));
        let found = compare(sides.0, sides.1, Samples::Same).expect("compared");
        assert_eq!(found.differences[0].about, About::Words);
    }

    #[test]
    fn a_track_that_is_made_has_no_samples_to_compare() {
        let mut made = movie();
        made.tracks[1] = Track::made(Kind::Audio, "aac");
        assert_eq!(found(|file| *file = made.clone()), []);
        made.tracks[1] = Track::made(Kind::Audio, "mp3");
        assert_eq!(against(&made, Samples::Same).differences.len(), 1);
    }

    #[test]
    fn lists_are_lined_up_again_after_a_gap() {
        use Step::{Changed, OnlyA, OnlyB, Same};
        let steps = |a: &str, b: &str| line_up(a.as_bytes(), b.as_bytes());
        assert_eq!(steps("abc", "abc"), [Same(0, 0), Same(1, 1), Same(2, 2)]);
        assert_eq!(steps("abc", "ac"), [Same(0, 0), OnlyA(1), Same(2, 1)]);
        assert_eq!(steps("bc", "abc"), [OnlyB(0), Same(0, 1), Same(1, 2)]);
        assert_eq!(steps("abc", "axc"), [Same(0, 0), Changed(1, 1), Same(2, 2)]);
        assert_eq!(steps("ab", "a"), [Same(0, 0), OnlyA(1)]);
        assert_eq!(steps("", "a"), [OnlyB(0)]);
    }

    /// Units behind their lengths, as an MP4 has them.
    fn units(list: &[&[u8]]) -> Vec<u8> {
        let mut sample = Vec::new();
        for unit in list {
            sample.extend((unit.len() as u32).to_be_bytes());
            sample.extend(*unit);
        }
        sample
    }

    #[test]
    fn settings_are_told_from_pictures() {
        let (delimiter, sps, pps) = (&[0x09, 0xf0][..], &[0x67, 1][..], &[0x68, 2][..]);
        let (words, slice) = (&[0x06, 5][..], &[0x65, 9, 9][..]);
        let bare = units(&[words, slice]);
        let full = units(&[delimiter, sps, pps, words, slice]);
        assert_eq!(pictures(&full, false).expect("units"), (bare.clone(), true));
        assert_eq!(pictures(&bare, false).expect("units"), (bare, false));

        // HEVC has its kinds of units one bit further up.
        let (vps, slice) = (&[32 << 1, 1, 7][..], &[19 << 1, 1, 9][..]);
        assert_eq!(
            pictures(&units(&[vps, slice]), true).expect("units"),
            (units(&[slice]), true)
        );
        assert!(pictures(&[0, 0, 0, 9, 0x65], false).is_err());
    }
}
