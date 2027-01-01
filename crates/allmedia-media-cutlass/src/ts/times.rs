//! The times in a transport stream: which of them hold, and where they are.
//!
//! The clock has 33 bits at 90 000 ticks a second and starts again from zero
//! after 26.5 hours, so two times are compared by the shorter way round, and
//! all are put on one line that goes on ([`Line`]).
//!
//! # A wrong one
//!
//! One damaged bit makes a time wrong by anything up to half a turn of the
//! clock. Taken as it is, it would move everything after it. A clock that
//! breaks between two pieces looks the same at first. What tells them apart is
//! the next time of the same stream: after a break it goes on from the new
//! place, and after a wrong one from the old. So every PES packet waits for
//! the next one that has a time ([`Times`]).
//!
//! That a time is far from where it is due does not make it wrong. Streams
//! have gaps, and a writer may do as it likes. So a time is only replaced when
//! one wrong bit explains it ([`Times::restored`]): with that bit put right it
//! lies where it is due, or between its neighbours where it did not before.
//! Then that is the time. Any other time is believed, and leaves the gap it
//! says. Only one that can't be right counts as if there were none: it goes back
//! inside a file, or is far from all there is before and after it in either
//! stream. A picture with such a time comes after the one before it. Sound is
//! left out, unless it fills the hole it is in to the end ([`Mended`]).
//!
//! # Far apart
//!
//! A picture may stand for minutes while the sound goes on, and an encoder may
//! write the sound of a whole clip before the first picture. So how far apart
//! two times are is no sign of damage, and neither is where the sound was when
//! a picture was written. Inside a file times only go forward: one that is in
//! order with those before and after it is right.
//!
//! # Between two files
//!
//! A clock breaks only between two pieces, and each is a file of its own.
//! Whether it did is told by the sound, which has no gaps: it goes on from one
//! file to the next, or it does not ([`Link`]). A picture beside a break has a
//! neighbour on one side only. It is right when it lies among the times the
//! sound has in the same file, or in those around it for as long as the sound
//! goes on ([`Span`]). The first sound of a clip is told by the next one and by
//! how long it lasts itself, or by the pictures of its file when the next one
//! is in another. The two may be further apart than it lasts: then sound is
//! missing between them, and the first is right all the same.
//!
//! Where that says nothing, as in a stream with no sound, a time is compared
//! with those around it and with what the other stream had when its PES packet
//! *started* ([`Sign`]).
//!
//! A time that is wrong by less than [`ROUNDING`] is not noticed. The copy
//! evens that out, and one that is then before the first of its file is moved
//! behind it.

use std::collections::VecDeque;

use cutlass_mpegts::{es::Pes, pes::RawPes, time};

/// How far two times that follow each other may be apart to belong
/// together: ten seconds.
pub(crate) const NEAR: i64 = 900_000;

/// A step back of up to this much is rounding: 50 ms.
pub(crate) const ROUNDING: i64 = 4500;

/// Times that agree but for their own rounding: 2 ms.
const EXACT: i64 = 180;

/// The same where a wrong bit is looked for: 1 ms. Four frames of sound at
/// 44.1 kHz last nearly as long as a bit is worth, and so do others.
const SAME: i64 = 90;

/// A time that is wrong by one bit is due no further from where that bit put
/// right brings it than this share of what the bit is worth. Three seconds, and
/// twice that and so on, are a 32nd more than a bit, and pictures often stand
/// for that long.
pub(crate) const SHARE: i64 = 64;

const SECOND: i64 = 90_000;

/// How long a picture may last, one that is not known to come at a steady
/// pace, when there is nothing but its own time to go by.
const MINUTE: i64 = 60 * SECOND;

/// The distance from one picture to the next while nothing says what it is.
pub(crate) const USUAL: i64 = 3000;

/// How many bytes, and PES packets, may wait for a time.
const WAITING: (usize, usize) = (4 * 1024 * 1024, 1024);

/// So many wrong times among [`RUN`] right ones are no damage. The writer has
/// put the times down in another order.
const WRONG: u32 = 3;
const RUN: u32 = 32;

/// How long before a picture is shown it may be decoded: five minutes. That
/// is two pictures that stand for as long as any do.
pub(crate) const AHEAD: i64 = 300 * SECOND;

/// The most that may lie between the last sound of one file and the first of
/// the next for the sound to have gone on, when nothing says how far its PES
/// packets are apart.
pub(crate) const JOINED: i64 = 2 * SECOND;

/// Of how many files is kept what each stream had in them.
const FILES: usize = 64;

/// How many pictures may wait for the sound of their file to start.
const LINE: usize = 64;

/// How many signs are kept: those of what waits, and of one that comes in.
const SIGNS: usize = LINE + 2;

/// Which of the two streams that are copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    Picture,
    Sound,
}

/// What comes next in one of them.
#[derive(Debug)]
pub(crate) enum Part<P> {
    Pes {
        pes: P,
        /// Whether its end is missing.
        short: bool,
    },
    /// Something is missing here.
    Break,
}

/// The one line all times of a program are put on.
#[derive(Default)]
pub(crate) struct Line {
    /// Where the last time that holds is, for each of the last files that has
    /// one. The two streams are not settled side by side, so one may still be
    /// in a file when the other is two clocks on.
    at: VecDeque<(u64, i64)>,
    /// The last time each of the two streams had, whether it holds or not.
    heard: [Option<Heard>; 2],
    /// The first time each had since a PES packet of the other started.
    since: [Option<Heard>; 2],
    /// The times each had in the last files.
    spans: [VecDeque<Span>; 2],
}

/// The times a stream had in one file so far, right or not.
#[derive(Debug, Clone, Copy)]
struct Span {
    file: u64,
    first: u64,
    last: u64,
    /// How far they reach to both sides of the first.
    least: i64,
    most: i64,
    /// How far the second is from the first.
    second: Option<i64>,
    /// The furthest that two in a row are apart, unless one is missing there.
    step: Option<i64>,
    /// The closest that two in a row are.
    least_step: Option<i64>,
    /// How long what has the last of them lasts, once that is known.
    lasts: i64,
    /// The first and the last moment something of it is shown, from the first
    /// time on, as far as it says that.
    shown: Option<(i64, i64)>,
    /// The last but one.
    before: Option<i64>,
}

impl Span {
    /// Whether a time lies among them, or no further from them than this.
    fn covers(&self, time: u64, slack: i64) -> bool {
        let off = distance(self.first, time);
        (self.least - slack..=self.most + slack).contains(&off)
            || [self.least, self.most]
                .iter()
                .any(|end| distance(moved(self.first, *end), time).abs() <= slack)
    }

    /// Whether one of them is shown then or decoded, or no further from it
    /// than this.
    fn has(&self, time: u64, slack: i64) -> bool {
        let off = distance(self.first, time);
        let is_shown = |(first, last)| (first - slack..=last + slack).contains(&off);
        self.covers(time, slack) || self.shown.is_some_and(is_shown)
    }

    /// Whether the sound goes on from the first of them, as far as is known.
    fn goes_on(&self) -> bool {
        self.second
            .is_none_or(|second| (-ROUNDING..=JOINED).contains(&second))
    }

    /// When the last of them ends, as far as that is known.
    fn ends(&self) -> u64 {
        moved(self.last, self.lasts)
    }

    /// When the first of them is shown.
    fn opens(&self) -> u64 {
        moved(self.first, self.shown.map_or(0, |(first, _)| first))
    }

    /// Takes the moment at which what has this time is shown.
    fn show(&mut self, time: u64, show: u64) {
        if (0..=AHEAD).contains(&distance(time, show)) {
            let off = distance(self.first, show);
            let (first, last) = self.shown.unwrap_or((off, off));
            self.shown = Some((first.min(off), last.max(off)));
            let before = if off > last { last } else { off };
            if before < last.max(off) {
                self.before = self.before.max(Some(before));
            }
        }
    }

    /// What happened to the clock between this file and the next that has some
    /// of the stream.
    fn link(&self, next: &Span) -> Link {
        let step = distance(self.last, next.first);
        let most = self.step.map_or(JOINED, |step| 2 * step + ROUNDING);
        // One PES packet may have the sound of a minute.
        let most = most.max(self.lasts + ROUNDING);
        match step {
            _ if step < -ROUNDING => Link::Back,
            _ if step > most => Link::Unknown,
            _ => Link::On,
        }
    }
}

/// What the other stream says of the clock between two times of this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Link {
    /// It went on, or both are in one file.
    On,
    /// It went back.
    Back,
    Unknown,
}

/// Whether a time is in order with one next to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    Yes,
    No,
    /// There is none next to it by the same clock.
    Free,
    /// It is not, and nothing says whether both are by the same clock.
    Unknown,
}

/// A time that a stream had, and the file it was in.
#[derive(Debug, Clone, Copy)]
struct Heard {
    time: u64,
    file: u64,
}

/// What the other stream had when a PES packet with this time started: the
/// last time before it and the first one after.
#[derive(Debug, Clone, Copy)]
struct Sign {
    time: u64,
    /// When the picture is shown, if that is another time.
    show: Option<u64>,
    /// The file it started in.
    file: u64,
    before: Option<Heard>,
    after: Option<Heard>,
}

impl Sign {
    /// Whether it is among the times that the sound had in its file, or no
    /// further from them than this. One that is decoded early is when it is
    /// shown.
    fn is_among(&self, sound: &Span, slack: i64) -> bool {
        let show = self
            .show
            .filter(|show| (0..=AHEAD).contains(&distance(self.time, *show)));
        sound.covers(self.time, slack) || show.is_some_and(|show| sound.covers(show, slack))
    }

    /// How far it is from a time.
    fn is_off(&self, from: u64) -> i64 {
        distance(self.time, from).abs()
    }

    /// The times of the other stream.
    fn others(&self) -> impl Iterator<Item = u64> {
        let others = [self.before, self.after].into_iter().flatten();
        others.map(|other| other.time)
    }

    /// Whether the other stream was no further from the time than this.
    fn is_near(&self, most: i64) -> bool {
        self.others()
            .any(|other| distance(other, self.time).abs() <= most)
    }

    /// The times of the other stream that were in this file.
    fn here(&self) -> impl DoubleEndedIterator<Item = u64> {
        let others = [self.before, self.after].into_iter().flatten();
        let file = self.file;
        let here = others.filter(move |other| other.file == file);
        here.map(|other| other.time)
    }

    /// Whether the other stream had a time in the same file that is near this
    /// one, and nearer to it than to `at`. Then both went to a new place.
    fn came_along(&self, at: u64) -> bool {
        self.here().any(|other| {
            let off = distance(other, self.time).abs();
            off <= NEAR && off < distance(other, at).abs()
        })
    }

    /// Whether the clock went back between this and the next, which is in a
    /// later file. This one is right beside the other stream, and that went
    /// back too or was far beyond the next.
    fn is_before_a_break(&self, next: &Self) -> bool {
        let is_beside = |sign: &Self, other: u64| distance(other, sign.time).abs() <= SECOND;
        let Some(last) = self.here().next_back() else {
            return false;
        };
        let went_back = match next.here().next() {
            Some(first) => distance(last, first) < -ROUNDING && is_beside(next, first),
            // One stream may be written a little ahead of the other.
            None => distance(last, next.time) < -SECOND,
        };
        self.file != next.file && went_back && self.here().any(|other| is_beside(self, other))
    }
}

impl Line {
    /// Takes a time that one of the streams has in a file, and when what has
    /// it is shown.
    fn hear(&mut self, which: Which, heard: Heard, show: Option<u64>) {
        self.note(which, heard);
        if let Some(span) = self.spans[which as usize].back_mut() {
            span.show(heard.time, show.unwrap_or(heard.time));
        }
    }

    fn note(&mut self, which: Which, Heard { time, file }: Heard) {
        let spans = &mut self.spans[which as usize];
        if let Some(span) = spans.back_mut().filter(|span| span.file == file) {
            let off = distance(span.first, time);
            (span.least, span.most) = (span.least.min(off), span.most.max(off));
            let step = distance(span.last, time);
            span.second.get_or_insert(step);
            let is_step = (1..=JOINED).contains(&step);
            if is_step {
                span.step = span.step.max(Some(step));
                span.least_step = Some(span.least_step.map_or(step, |least| least.min(step)));
            }
            (span.last, span.lasts) = (time, 0);
            return;
        }
        if spans.len() >= FILES {
            spans.pop_front();
        }
        spans.push_back(Span {
            file,
            first: time,
            last: time,
            least: 0,
            most: 0,
            second: None,
            step: None,
            least_step: None,
            lasts: 0,
            shown: None,
            before: None,
        });
    }

    /// Takes how long the sound lasts that has the last time of a file.
    fn lasts(&mut self, which: Which, Heard { time, file }: Heard, lasts: i64) {
        let mut spans = self.spans[which as usize].iter_mut().rev();
        if let Some(span) = spans.find(|span| (span.file, span.last) == (file, time)) {
            span.lasts = lasts;
        }
    }

    /// What one of the streams had in a file.
    fn span(&self, which: Which, file: u64) -> Option<&Span> {
        self.spans[which as usize]
            .iter()
            .find(|span| span.file == file)
    }

    /// The same, and for a file that has none of it, what it had in the last
    /// file before that has some and in the first after.
    fn spans_near(&self, which: Which, file: u64) -> [Option<&Span>; 2] {
        if let Some(span) = self.span(which, file) {
            return [Some(span), None];
        }
        let mut spans = self.spans[which as usize].iter();
        let before = spans.clone().rev().find(|span| span.file < file);
        [before, spans.find(|span| span.file > file)]
    }

    /// Whether a time is among those one of the streams has in a file, or in
    /// those before and after it for as long as they go on. It may be written
    /// so far ahead that what belongs together is in different files.
    fn covers(&self, which: Which, file: u64, is_among: impl Fn(&Span) -> bool) -> bool {
        let spans = &self.spans[which as usize];
        let [first, second] = self.spans_near(which, file);
        [first, second].into_iter().flatten().any(|near| {
            let goes_on = |pair: &(&Span, &Span)| pair.0.link(pair.1) == Link::On;
            let after = spans.iter().filter(|span| span.file >= near.file);
            let mut after = after.clone().zip(after.skip(1)).take_while(goes_on);
            let before = spans.iter().rev().filter(|span| span.file <= near.file);
            let before = before.clone().skip(1).zip(before);
            let mut before = before.take_while(goes_on);
            is_among(near)
                || after.any(|(_, span)| is_among(span))
                || before.any(|(span, _)| is_among(span))
        })
    }

    /// What the times of one of the streams say of the clock between two
    /// files. Where one of them has none of it, those around them say it.
    fn link(&self, which: Which, from: u64, to: u64) -> Link {
        if from == to {
            return Link::On;
        }
        let mut spans = self.spans[which as usize].iter();
        let before = spans.clone().rev().find(|span| span.file <= from);
        let after = spans.find(|span| span.file >= to);
        let Some((from, to)) = before.zip(after) else {
            return Link::Unknown;
        };
        let spans = self.spans[which as usize].iter();
        let between = spans.filter(|span| (from.file..=to.file).contains(&span.file));
        let links = between.clone().zip(between.skip(1));
        let links = links.map(|(a, b)| a.link(b));
        links.fold(Link::On, |all, link| match (all, link) {
            (Link::Back, _) | (_, Link::Back) => Link::Back,
            (Link::Unknown, _) => all,
            _ => link,
        })
    }

    /// Puts a time on the line, at the place that is nearest to the last of its
    /// file. That may be of the other stream, and what is in one file is by one
    /// clock. The first of a file goes where it is nearest to the file before.
    fn place(&mut self, raw: u64, file: u64) -> i64 {
        // The line starts one turn in, so that what comes a little before
        // the first time is not below zero.
        let first = time::WRAP.saturating_add(i64::try_from(raw).unwrap_or(0));
        let at = time::unwrap(raw, self.near(file).unwrap_or(first));
        let after = self.at.partition_point(|(other, _)| *other < file);
        match self.at.get_mut(after) {
            Some((other, last)) if *other == file => *last = at,
            _ => self.at.insert(after, (file, at)),
        }
        if self.at.len() > FILES {
            self.at.pop_front();
        }
        at
    }

    /// The last time that holds in a file, or in the nearest that has one.
    fn near(&self, file: u64) -> Option<i64> {
        let before = self.at.iter().rev().find(|(other, _)| *other <= file);
        Some(before.or(self.at.front())?.1)
    }

    /// When one of the streams ends that goes on in this file, in the times of
    /// a picture that was decoded at `near`.
    pub(crate) fn ends(&self, which: Which, file: u64, near: i64) -> Option<i64> {
        let first = self.spans_near(which, file).into_iter().flatten().next()?;
        let spans = self.spans[which as usize].iter();
        let after = spans.filter(|span| span.file > first.file);
        let mut last = first;
        for span in after {
            if last.link(span) != Link::On {
                break;
            }
            last = span;
        }
        Some(time::unwrap(last.ends(), near))
    }

    /// Whether a file ends with a picture that others are to be shown right in
    /// front of, which are not there: they are decoded after it. `lasts` is how
    /// long one stands. Where they stand for long, a gap says nothing.
    pub(crate) fn ends_early(&self, file: u64, lasts: Option<i64>) -> bool {
        let picture = self.span(Which::Picture, file);
        let last_two = picture.and_then(|span| span.shown.map(|(_, last)| last).zip(span.before));
        let lasts = lasts.filter(|lasts| is_moving(*lasts));
        last_two
            .zip(lasts)
            .is_some_and(|((last, before), lasts)| last - before > lasts + lasts / 2)
    }

    /// Whether the sound of a file ends while its last picture is shown, which
    /// lasts so long. That goes for one picture only. A file with no sound has
    /// it in the one before, when it is written ahead.
    ///
    /// It says little alone: what is written last ends beside some picture in the
    /// middle of a file too.
    pub(crate) fn end_together(&self, file: u64, lasts: i64) -> bool {
        let sound = self.spans_near(Which::Sound, file)[0];
        let sound = sound.filter(|sound| sound.lasts > 0);
        let over = self.over(file, lasts);
        sound.zip(over).is_some_and(|(sound, over)| {
            (-lasts / 2..lasts / 2).contains(&distance(over, sound.ends()))
        })
    }

    /// Whether the last PES packet of sound in a file is shorter than any that
    /// another follows in its file. Then it has what was left.
    pub(crate) fn ends_with_a_rest(&self, file: u64) -> bool {
        let steps = self.spans[Which::Sound as usize].iter();
        let least = steps.filter_map(|span| span.least_step).min();
        let sound = self.span(Which::Sound, file);
        sound
            .zip(least)
            .is_some_and(|(sound, least)| sound.lasts > 0 && sound.lasts + EXACT < least)
    }

    /// Whether the sound of a file may be over with its last slide, which stands
    /// so long: the last PES packet of it starts before that is over and ends
    /// after that. And it ends right there, or is shorter than others are,
    /// because it has what was left. Not all say where they end.
    ///
    /// Without any sound nothing says that it is. A file may have a slide alone,
    /// whose sound is in others.
    pub(crate) fn may_end_with_a_slide(&self, file: u64, lasts: i64) -> bool {
        let [Some(sound), _] = self.spans_near(Which::Sound, file) else {
            return false;
        };
        let Some(over) = self.over(file, lasts).filter(|_| sound.file == file) else {
            return true;
        };
        let most = self.spans[Which::Sound as usize].iter();
        let most = most.filter_map(|span| span.step).max();
        let after = distance(sound.last, over);
        let is_beside = distance(over, sound.ends()).abs() <= lasts;
        let is_rest = most.is_none_or(|most| sound.lasts + EXACT < most);
        after >= -ROUNDING
            && most.is_none_or(|most| after <= most + EXACT)
            && (sound.lasts == 0 || is_beside || is_rest)
    }

    /// When the last picture of a file is over, which lasts so long.
    fn over(&self, file: u64, lasts: i64) -> Option<u64> {
        let picture = self.span(Which::Picture, file)?;
        let shown = picture.shown.map_or(picture.most, |(_, last)| last);
        Some(moved(picture.first, shown + lasts))
    }

    /// How far the sound that was written so far goes beyond this time of a
    /// picture, when that is known. `here` is the file it has to be in.
    pub(crate) fn lead(&self, time: u64, here: Option<u64>) -> Option<i64> {
        let sound = self.spans[Which::Sound as usize].back()?;
        let is_it = sound.lasts > 0 && here.is_none_or(|file| file == sound.file);
        is_it.then(|| distance(time, sound.ends()))
    }

    /// Whether a time that one of the streams starts a file with is before its
    /// last, or so long after it that the clock is at another place.
    pub(crate) fn is_elsewhere(&self, which: Which, time: u64) -> bool {
        let last = self.heard[which as usize];
        last.is_some_and(|last| !(-ROUNDING..=MINUTE).contains(&distance(last.time, time)))
    }

    /// Whether the times of one of the streams only go forward from one file to
    /// another. `None` while nothing of it was there in that one or after it.
    pub(crate) fn goes_forward(&self, which: Which, from: u64, to: u64) -> Option<bool> {
        let mut spans = self.spans[which as usize].iter();
        let mut last = spans.find(|span| span.file >= from)?;
        if last.file != from {
            return Some(false);
        }
        for span in spans {
            if distance(last.last, span.first) < -ROUNDING {
                return Some(false);
            }
            if span.file >= to {
                return Some(true);
            }
            last = span;
        }
        None
    }

    /// When the last that one of the streams had ends.
    pub(crate) fn reached(&self, which: Which) -> Option<i64> {
        let last = self.spans[which as usize].back()?;
        Some(time::unwrap(last.ends(), self.near(last.file)?))
    }
}

/// The times of one stream.
pub(crate) struct Times {
    which: Which,
    /// The last time that holds.
    at: Option<u64>,
    /// The file it was in.
    file: u64,
    /// The first time in that file.
    first: Option<u64>,
    /// How far from it the next is due.
    step: Option<i64>,
    /// How far the last two that hold are apart, however far that is.
    apart: Option<i64>,
    /// The signs of the PES packets that started and are not settled.
    signs: VecDeque<Sign>,
    /// What waits to be sure of a time: a PES packet that has one, and what
    /// came after it, with the length of its sound where that is known. More
    /// may wait where a clock starts. Of two times that don't agree it takes a
    /// third to say which is wrong, or the sound, when that comes.
    waiting: VecDeque<(Part<RawPes>, Option<i64>)>,
    /// Wrong times, and how many held since the last of them.
    wrong: u32,
    held: u32,
}

impl Times {
    pub(crate) fn new(which: Which) -> Self {
        Self {
            which,
            at: None,
            file: 0,
            first: None,
            step: None,
            apart: None,
            signs: VecDeque::new(),
            waiting: VecDeque::new(),
            wrong: 0,
            held: 0,
        }
    }

    /// How far the last two that hold are apart.
    pub(crate) fn apart(&self) -> Option<i64> {
        self.apart
    }

    /// The bytes that wait.
    pub(crate) fn waiting(&self) -> usize {
        let parts = self.waiting.iter();
        parts
            .map(|(part, _)| match part {
                Part::Pes { pes, .. } => pes.payload.len(),
                Part::Break => 0,
            })
            .sum()
    }

    /// A PES packet with this time starts. All of it may come much later: many
    /// say where they end only by the start of the next.
    /// `show` is when it is shown, if it says so.
    pub(crate) fn starts(&mut self, time: u64, show: Option<u64>, file: u64, line: &mut Line) {
        let (this, other) = (self.which as usize, 1 - self.which as usize);
        let after = line.since[other].take();
        if let Some(last) = self.signs.back_mut() {
            last.after = after;
        }
        if self.signs.len() >= SIGNS {
            self.signs.pop_front();
        }
        self.signs.push_back(Sign {
            time,
            show,
            file,
            before: line.heard[other],
            after: None,
        });
        let heard = Heard { time, file };
        line.hear(self.which, heard, show);
        line.heard[this] = Some(heard);
        line.since[this].get_or_insert(heard);
    }

    /// The sign of the first PES packet with this time, from the one with this
    /// number on. Two clips may have the same times.
    fn sign(&self, from: usize, time: u64, file: u64, line: &Line) -> Sign {
        let place = self.place_of(from, time);
        let known = place.and_then(|place| self.signs.get(place));
        let mut sign = known.copied().unwrap_or(Sign {
            time,
            show: None,
            file,
            before: None,
            after: None,
        });
        if place.is_some_and(|place| place + 1 == self.signs.len()) {
            sign.after = line.since[1 - self.which as usize];
        }
        sign
    }

    fn place_of(&self, from: usize, time: u64) -> Option<usize> {
        let mut signs = self.signs.iter().skip(from);
        Some(from + signs.position(|sign| sign.time == time)?)
    }

    /// Takes what comes next and adds what is ready to `out`. `lasts` is the
    /// length of the sound that starts in it.
    pub(crate) fn take(
        &mut self,
        part: Part<RawPes>,
        lasts: Option<i64>,
        line: &mut Line,
        out: &mut Vec<Part<Pes>>,
    ) -> Result<(), String> {
        if let (Part::Pes { pes, .. }, Some(time)) = (&part, stated(&part)) {
            let file = pes.position;
            let is_it = |sign: &Sign| (sign.time, sign.file) == (time, file);
            if !self.signs.iter().any(is_it) {
                self.starts(time, pes.pts, pes.position, line);
            }
            line.lasts(self.which, Heard { time, file }, lasts.unwrap_or(0));
            self.settle(Some(time), line, out)?;
        } else if self.waiting.is_empty() {
            out.push(part.map(|pes| with(pes, None, None)));
            return Ok(());
        }
        self.waiting.push_back((part, lasts));
        if self.waiting.len() > WAITING.1 || self.waiting() > WAITING.0 {
            self.settle(None, line, out)?;
        }
        Ok(())
    }

    /// Gives out what waits for a time. `next` is that time, or `None` when
    /// it isn't waited for any longer.
    pub(crate) fn settle(
        &mut self,
        next: Option<u64>,
        line: &mut Line,
        out: &mut Vec<Part<Pes>>,
    ) -> Result<(), String> {
        while let Some((part, lasts)) = self.waiting.pop_front() {
            let (Part::Pes { pes, short }, Some(time)) = (&part, stated(&part)) else {
                // It has no time, and that before it has been settled.
                out.push(part.map(|pes| with(pes, None, None)));
                continue;
            };
            let short = *short;
            let rival = self.waiting.iter().find_map(|(part, _)| stated(part));
            let mut others = self.waiting.iter().filter_map(|(part, _)| stated(part));
            let third = others.nth(1);
            let untimed = self.waiting.iter();
            let untimed = untimed.take_while(|(part, _)| stated(part).is_none());
            let next_time = rival.or(next);
            let place = self.place_of(0, time);
            let later = place.map_or(0, |place| place + 1);
            let around = Around {
                sign: self.sign(0, time, pes.position, line),
                next_sign: next_time.map(|time| self.sign(later, time, pes.position, line)),
                time,
                next: next_time,
                after: rival.and(third.or(next)),
                over: next.is_none(),
                is_new_file: self.file != pes.position,
                lasts: untimed.fold(lasts, |sum, (part, lasts)| match part {
                    Part::Pes { .. } => Some(sum?.saturating_add((*lasts)?)),
                    Part::Break => sum,
                }),
                next_lasts: self
                    .waiting
                    .iter()
                    .find(|(part, _)| stated(part).is_some())
                    .and_then(|(_, lasts)| *lasts),
            };
            let Some(holds) = self.holds(&around, line) else {
                self.waiting.push_front((part, lasts));
                return Ok(());
            };
            if let Some(place) = place {
                self.signs.drain(..=place);
            }
            // One that nothing explains is taken as it is.
            let mended = (!holds).then(|| self.mended(&around, line)).flatten();
            if let Some(mended) = mended {
                self.count_wrong()?;
                let Part::Pes { pes, .. } = part else {
                    continue;
                };
                out.push(self.put(pes, short, mended, &around, line));
                continue;
            }
            // One that is a little before the first of its file is moved
            // behind it. One of the two is wrong by too little to be noticed.
            let is_before = |first: u64| {
                !around.is_new_file && (-ROUNDING..=0).contains(&distance(first, time))
            };
            if self.first.is_some_and(is_before) {
                let Part::Pes { pes, .. } = part else {
                    continue;
                };
                let place = self.usual_place(&around, line);
                let mended = place.map_or(Mended::Nowhere, Mended::Follows);
                out.push(self.put(pes, short, mended, &around, line));
                continue;
            }
            self.held = self.held.saturating_add(1);
            if self.held > RUN {
                self.wrong = 0;
            }
            let stepped = self.at.map(|at| distance(at, time));
            self.apart = stepped.filter(|step| *step > 0).or(self.apart);
            let stepped = stepped.filter(|step| (1..=NEAR).contains(step));
            self.step = match self.which {
                Which::Picture => stepped.or(self.step),
                Which::Sound => around.lasts,
            };
            let decode = line.place(time, pes.position);
            let shown = match self.which {
                Which::Picture => self.shown_with_sound(&around, line),
                Which::Sound => None,
            };
            let show = shown.or(pes.pts).map(|raw| time::unwrap(raw, decode));
            self.goes_to(time, pes.position);
            out.push(part.map(|pes| with(pes, show, Some(decode))));
        }
        Ok(())
    }

    /// This is the last time now.
    fn goes_to(&mut self, time: u64, file: u64) {
        if self.at.is_none() || self.file != file {
            self.first = Some(time);
        }
        (self.at, self.file) = (Some(time), file);
    }

    fn count_wrong(&mut self) -> Result<(), String> {
        self.held = 0;
        self.wrong += 1;
        // Sound comes in one order only.
        if self.which == Which::Picture && self.wrong >= WRONG {
            return Err(
                "the times of its video go back and forth, so its pictures can't be put in order"
                    .into(),
            );
        }
        Ok(())
    }

    /// Whether a time is right. `None` when more has to come to tell.
    fn holds(&self, around: &Around, line: &Line) -> Option<bool> {
        let told = match self.which {
            Which::Picture => self.holds_in_its_file(around, line),
            Which::Sound => self.holds_by_lengths(around, line),
        };
        match told {
            Told::Is(holds) => Some(holds),
            Told::Later if !around.over => None,
            Told::Later | Told::Nothing => self.holds_by_others(around, line),
        }
    }

    /// Whether the time of a picture is right, as far as its file says.
    ///
    /// Inside a file times only go forward, so one that is in order with those
    /// next to it is right, however far apart they are and wherever the sound
    /// is at that moment: that may be written long before the pictures. The
    /// sound also says whether the clock went on between two files. Where a
    /// clock starts or ends there is nothing to be in order with. There a time
    /// is right that lies among those the sound has in the same file.
    fn holds_in_its_file(&self, around: &Around, line: &Line) -> Told {
        let Around { time, next, .. } = *around;
        let sign = &around.sign;
        let sounds = line.spans_near(Which::Sound, sign.file);
        let sound = sounds[0].or(sounds[1]);
        let order = |near: Option<(u64, u64)>, is_before: bool| {
            let Some((other, file)) = near else {
                return Order::Free;
            };
            let (from, to, files) = match is_before {
                true => (other, time, (file, sign.file)),
                false => (time, other, (sign.file, file)),
            };
            let in_order = distance(from, to) >= -ROUNDING;
            match line.link(Which::Sound, files.0, files.1) {
                Link::Back => Order::Free,
                _ if in_order => Order::Yes,
                Link::On => Order::No,
                Link::Unknown => Order::Unknown,
            }
        };
        let before = order(self.at.map(|at| (at, self.file)), true);
        let next_file = around.next_sign.map(|next| next.file);
        let after = order(next.zip(next_file), false);
        let [picture, heard] = line.heard;
        let is_read = |file: u64| picture.is_some_and(|last| last.file == file);
        let is_due = |file: u64| is_read(file) && line.span(Which::Sound, file).is_none();
        let may_come = heard.is_some()
            && self.waiting.len() < LINE
            && !around.over
            && (is_due(sign.file) || next_file.is_some_and(is_due));
        let goes_on = line.link(Which::Sound, self.file, sign.file) == Link::On;
        let is_among =
            |slack| line.covers(Which::Sound, sign.file, |sound| sign.is_among(sound, slack));
        if self.is_before_the_second_sound(around, line) {
            return Told::Later;
        }
        match (before, after) {
            _ if self.is_shown_between(around)
                || self.is_shown_before(around)
                || self.is_decoded_too_early(around, line)
                || self.starts_late(around, line) =>
            {
                Told::Is(false)
            }
            (Order::Yes, Order::Yes) => Told::Is(true),
            (Order::Free, _) if self.is_shown_early(around, line) => Told::Is(false),
            (Order::Free, Order::Yes | Order::Free) if is_among(NEAR) => Told::Is(true),
            (Order::Yes, Order::Free) if next.is_some() => match (self.at, sound) {
                (Some(at), Some(sound)) => {
                    let is_due = self
                        .step
                        .is_some_and(|step| (distance(at, time) - step).abs() <= EXACT);
                    let holds = is_due
                        || is_among(SECOND)
                        || self.holds_at_the_end(at, around, Some(sound.last));
                    Told::Is(holds)
                }
                _ => Told::Nothing,
            },
            // Only when the next one is no better did the pictures go back
            // where the sound did not.
            (Order::No, Order::Yes) => match self.at.zip(next) {
                Some((at, next)) if distance(at, next) >= -ROUNDING => {
                    let due = self.step.map(|step| moved(at, step));
                    Told::Is(around.is_new_file && is_early(sign, at, next, due, sound))
                }
                _ => Told::Nothing,
            },
            (Order::No, Order::Free) => Told::Is(false),
            // The first of a file may be wrong where the clock starts anew.
            (Order::Yes, Order::No) if around.is_new_file && !goes_on => match around.next_sign {
                _ if may_come => Told::Later,
                Some(next) => is_the_right_first(sign, &next, sound, around.after),
                None => Told::Nothing,
            },
            (Order::Yes, Order::No) => match self.at.zip(next) {
                Some((at, next)) => self.is_the_right_one(at, next, around),
                None => Told::Nothing,
            },
            (Order::Free, Order::No) => match around.next_sign {
                Some(next) => is_the_right_first(sign, &next, sound, around.after),
                None => Told::Nothing,
            },
            // The next is not where a clock that started here would have it.
            (Order::Unknown, Order::No) if is_among(SECOND) => match around.next_sign {
                Some(next) => is_the_right_first(sign, &next, sound, around.after),
                None => Told::Nothing,
            },
            // Its sound may still come, or that of the next file.
            (Order::Unknown, _) | (_, Order::Unknown) if may_come => Told::Later,
            // Both are where the sound was, which is written long before them.
            (Order::Yes, Order::Unknown) | (Order::Unknown, Order::Yes)
                if self.is_out_of_turn(around, line) =>
            {
                Told::Is(false)
            }
            // It was not there on one side, or left a gap. That it is where
            // this one is says enough.
            (Order::Unknown, Order::Yes | Order::Free)
            | (Order::Yes | Order::Free, Order::Unknown)
                if is_among(SECOND) =>
            {
                Told::Is(true)
            }
            _ => Told::Nothing,
        }
    }

    /// Whether a picture would be decoded after it is shown and after the next
    /// one, and is shown between its neighbours. Then only the time it is
    /// decoded at is wrong.
    fn is_shown_between(&self, around: &Around) -> bool {
        let Some(((at, next), show)) = self.at.zip(around.next).zip(around.sign.show) else {
            return false;
        };
        let is_late = |than: u64| distance(than, around.time) > ROUNDING;
        is_late(show)
            && is_late(next)
            && distance(at, show) >= -ROUNDING
            && distance(show, next) >= -SECOND
    }

    /// Whether a picture would be decoded after it is shown, or far too early,
    /// and one bit puts that between the one before it in its file and the
    /// moment it is shown.
    fn is_shown_before(&self, around: &Around) -> bool {
        let last = self.at.filter(|_| !around.is_new_file);
        let Some((at, show)) = last.zip(around.sign.show) else {
            return false;
        };
        let is_between = |time| distance(at, time) > 0 && distance(time, show) >= 0;
        (0..=AHEAD).contains(&distance(at, show))
            && !(-ROUNDING..=AHEAD).contains(&distance(around.time, show))
            && is_one_bit_off(around.time, is_between)
    }

    /// Whether the first picture of a clock is shown before it is decoded, and
    /// nearer to where the sound starts. Then the other is wrong.
    fn is_shown_early(&self, around: &Around, line: &Line) -> bool {
        let is_first = self.at.is_none() || around.is_new_file;
        let sound = line.span(Which::Sound, around.sign.file);
        let show = around.sign.show.filter(|_| is_first);
        let Some((sound, show)) = sound.map(|sound| sound.first).zip(show) else {
            return false;
        };
        let is_before = distance(show, around.time) > ROUNDING;
        let is_nearer = distance(sound, show).abs() < around.sign.is_off(sound);
        let is_in_order = around.next.is_none_or(|next| distance(show, next) >= 0);
        is_before && is_nearer && is_in_order
    }

    /// Whether a time comes after the next one, which goes on into the one after
    /// that, or before the last, and one bit puts it in its turn. The next is
    /// among the times of the sound before it, so no clock starts there.
    fn is_out_of_turn(&self, around: &Around, line: &Line) -> bool {
        let (Some(at), Some(next)) = (self.at, around.next_sign) else {
            return false;
        };
        let is_silent = |file| line.span(Which::Sound, file).is_none();
        let is_back = distance(around.time, at) > ROUNDING;
        let is_told = match around.after {
            _ if is_back => is_silent(around.sign.file),
            Some(after) => {
                distance(next.time, around.time) > ROUNDING && in_order(at, next.time, after)
            }
            None => false,
        };
        let is_with_sound = line.covers(Which::Sound, next.file, |sound| {
            next.is_among(sound, SECOND)
        });
        let is_between = |time| distance(at, time) > 0 && distance(time, next.time) > 0;
        is_told && is_with_sound && is_one_bit_off(around.time, is_between)
    }

    /// Whether the first picture of a clock would be decoded longer before it
    /// is shown than any is, and the moment it is shown is the one that fits
    /// the sound of its file, or the next picture.
    fn is_decoded_too_early(&self, around: &Around, line: &Line) -> bool {
        let sign = &around.sign;
        let is_first = self.at.is_none() || around.is_new_file;
        let Some(show) = sign.show.filter(|_| is_first) else {
            return false;
        };
        let sound = line.span(Which::Sound, sign.file).map(|sound| sound.first);
        distance(around.time, show) > AHEAD
            && sound
                .or(around.next)
                .is_none_or(|near| distance(show, near).abs() < sign.is_off(near))
    }

    /// Whether the first picture of a clock is far from where the sound of its
    /// file starts, and the second sound can still say which of them is wrong.
    /// They start together, so one bit explains the one as well as the other.
    fn is_before_the_second_sound(&self, around: &Around, line: &Line) -> bool {
        let sign = &around.sign;
        let is_first = self.at.is_none() || around.is_new_file;
        let sound = line.span(Which::Sound, sign.file);
        let is_far = |sound: &Span| {
            let mut times = [Some(sign.time), sign.show].into_iter().flatten();
            sound.second.is_none() && times.any(|time| distance(time, sound.first).abs() > NEAR)
        };
        let is_read =
            line.heard[Which::Picture as usize].is_some_and(|last| last.file == sign.file);
        is_first
            && is_read
            && !around.over
            && self.waiting.len() < LINE
            && sound.is_some_and(is_far)
    }

    /// Whether the first picture of a clock comes long after the sound of its
    /// file starts, and one bit makes it start with that. What is shown from
    /// there on is that picture in any case. Where there is no second sound, it
    /// may be the first that is wrong, and then the next pictures come at their
    /// pace after this one.
    fn starts_late(&self, around: &Around, line: &Line) -> bool {
        let sign = &around.sign;
        let is_first = self.at.is_none() || around.is_new_file;
        let sound = line.span(Which::Sound, sign.file);
        is_first
            && self.may_be_new(around, line)
            && sound.is_some_and(|sound| {
                let is_with_it = |time| distance(time, sound.first).abs() <= ROUNDING;
                sound.goes_on()
                    && distance(sound.first, around.time) > NEAR
                    && is_one_bit_off(around.time, is_with_it)
                    && !(sound.second.is_none() && around.is_paced_from(around.time, sound.first))
            })
    }

    /// Whether a clock starts with this picture, as far as the sound says.
    fn may_be_new(&self, around: &Around, line: &Line) -> bool {
        self.at.is_none() || line.link(Which::Sound, self.file, around.sign.file) != Link::On
    }

    /// When the first picture of a clock is shown, if the time it says is wrong
    /// and nowhere near the sound of its file. One bit makes it start with
    /// that.
    fn shown_with_sound(&self, around: &Around, line: &Line) -> Option<u64> {
        let sign = &around.sign;
        let show = sign.show.filter(|_| self.may_be_new(around, line))?;
        let sound = line.span(Which::Sound, sign.file)?;
        // It is no measure when it is wrong itself. As long as there is no second
        // one to say so, the time the picture is decoded at has to be nearer to
        // it, where there is such a time.
        let is_told = sound.second.is_some()
            || show == around.time
            || sign.is_off(sound.first) < sign.is_off(show);
        let sound = (is_told && sound.goes_on()).then_some(sound.first)?;
        let is_with_it = |show| distance(show, sound).abs() <= ROUNDING;
        let is_wrong = distance(show, sound).abs() > NEAR && is_one_bit_off(show, is_with_it);
        // When the next picture is with this one, it is the sound that is wrong.
        let next = around.next_sign.map(|next| next.show.unwrap_or(next.time));
        let is_led = next.is_some_and(|next| {
            distance(show, next).abs() < distance(sound, next).abs()
                && !(-SECOND..=AHEAD).contains(&distance(sound, next))
        });
        (is_wrong && !is_led && (0..=AHEAD).contains(&distance(around.time, sound)))
            .then_some(sound)
    }

    /// Which of two times in one file is right that are the wrong way round,
    /// this one or the next, when both come after the last that holds.
    fn is_the_right_one(&self, at: u64, next: u64, around: &Around) -> Told {
        let time = around.time;
        let step = distance(at, time);
        if distance(at, next) < -ROUNDING {
            return Told::Is(true);
        }
        if self.step.is_some_and(|due| (step - due).abs() <= EXACT) {
            return Told::Is(true);
        }
        let Some(after) = around.after else {
            return Told::Later;
        };
        match (distance(time, after) >= 0, distance(next, after) >= 0) {
            (false, true) => Told::Is(false),
            (true, false) => Told::Is(true),
            // Either would do. The pace says it, that before them or the one
            // that goes on after them.
            (true, true) => {
                let two = distance(at, next);
                let is_steady = (two - 2 * distance(next, after)).abs() <= ROUNDING;
                Told::Is(!self.is_paced(two / 2) && !is_steady)
            }
            (false, false) => Told::Nothing,
        }
    }

    /// Whether the time of sound is right, as far as the lengths of the sound
    /// say. That is asked only at the start of a stream, and of a file whose
    /// sound does not go on from the last.
    ///
    /// The next sound may be in another file. That may have a clock of its own,
    /// so then the pictures have to say it.
    fn holds_by_lengths(&self, around: &Around, line: &Line) -> Told {
        let begins = around.lasts_until_next();
        if around.is_last_of_file() && !begins.is_some_and(|begins| fits(begins, around.time)) {
            return self.holds_by_pictures(around, line);
        }
        let Some(begins) = begins else {
            return Told::Nothing;
        };
        if !self.may_start(around, begins) || !self.may_start(around, around.time) {
            return Told::Nothing;
        }
        if fits(begins, around.time) {
            return Told::Is(true);
        }
        // Sound may be missing between the two. Only when one bit puts this one
        // right before the next is it wrong.
        let is_flipped = is_one_bit_off(around.time, |time| is_same(time, begins));
        match around.is_next_right() {
            None if is_flipped => Told::Later,
            Some(true) if is_flipped => Told::Is(false),
            _ if self.is_with_pictures(around, line) => Told::Is(true),
            _ => Told::Nothing,
        }
    }

    /// Whether sound starts among the times that the pictures of its file have.
    fn is_with_pictures(&self, around: &Around, line: &Line) -> bool {
        let pictures = line.span(Which::Picture, around.sign.file);
        pictures.is_some_and(|pictures| pictures.has(around.time, SECOND))
    }

    /// Whether the time of the last sound of a file is right that goes on
    /// neither from the sound before it nor into that of the next file. It is
    /// when it lies among the times of the pictures that belong to it.
    fn holds_by_pictures(&self, around: &Around, line: &Line) -> Told {
        if !self.may_start(around, around.time) {
            return Told::Nothing;
        }
        let file = around.sign.file;
        let is_among =
            |time, slack| line.covers(Which::Picture, file, |pictures| pictures.has(time, slack));
        let places = self.places(around, line);
        if places.iter().flatten().next().is_some() && !is_among(around.time, SECOND) {
            return Told::Is(false);
        }
        // The pictures go on as if the sound did too. One wrong bit is damage
        // then, and anything else is a gap in the sound.
        let [before, after] = places.map(|place| {
            place.is_some_and(|place| is_one_bit_off(around.time, |time| is_same(time, place)))
        });
        match around.is_next_right() {
            _ if after => return Told::Is(false),
            None if before && !around.over => return Told::Later,
            Some(true) if before => return Told::Is(false),
            _ => {}
        }
        if let [Some(_), Some(_)] = places {
            return Told::Nothing;
        }
        if is_among(around.time, NEAR) {
            return Told::Is(true);
        }
        // Nor does a slide say whether the clock went on to the next file. But one
        // bit has the sound go on into that, and start with the picture.
        let next = around.lasts_until_next();
        let is_right = |time| {
            is_among(time, SECOND) && (around.over || next.is_some_and(|next| is_same(time, next)))
        };
        match is_one_bit_off(around.time, is_right) {
            true => Told::Is(false),
            false => Told::Nothing,
        }
    }

    /// Where the last sound of a file would be if it went on into the next
    /// file, and if it went on from the last, as far as the pictures went on
    /// there.
    fn places(&self, around: &Around, line: &Line) -> [Option<u64>; 2] {
        let file = around.sign.file;
        let is_there = |place: &u64| {
            line.covers(Which::Picture, file, |pictures| {
                pictures.has(*place, SECOND)
            })
        };
        let goes_on = |from, to| line.link(Which::Picture, from, to) == Link::On;
        let is_steady = around
            .next_sign
            .is_some_and(|next| goes_on(file, next.file));
        let before = around.lasts_until_next().filter(|_| is_steady);
        let due = self.at.zip(self.step).map(|(at, step)| moved(at, step));
        let after = due.filter(|_| goes_on(self.file, file));
        [before, after].map(|place| place.filter(is_there))
    }

    /// Whether sound with this time does not go on from the last, and need
    /// not.
    fn may_start(&self, around: &Around, time: u64) -> bool {
        let due = self.at.zip(self.step).map(|(at, step)| moved(at, step));
        (self.at.is_none() || around.is_new_file) && !due.is_some_and(|due| fits(due, time))
    }

    /// The same where the files say nothing: by those before and after it in
    /// the same stream, and then by where the other stream was when it
    /// started.
    fn holds_by_others(&self, around: &Around, line: &Line) -> Option<bool> {
        let Around {
            time, next, after, ..
        } = *around;
        let next_sign = around.next_sign.as_ref();
        if next_sign.is_some_and(|next| around.sign.is_before_a_break(next)) {
            // So the next says nothing of this one.
            return Some(true);
        }
        let is_near = around.sign.is_near(NEAR);
        let is_next_new = next_sign.is_some_and(|next| next.file != around.sign.file);
        // Whether a clock starts anew with this one.
        let is_new = |at: u64| around.is_new_file && around.sign.came_along(at);
        // How long until the next, as far as that is known.
        let lasts = match self.which {
            Which::Picture => self.step,
            Which::Sound => around.lasts,
        };
        Some(match (self.at, next) {
            (None, None) => true,
            (None, Some(next)) if follows(time, next) => true,
            (None, Some(next)) => {
                let is_next_near = around.next_sign.is_some_and(|sign| sign.is_near(NEAR));
                let until = distance(time, next);
                // The sound may start long after the first picture.
                let is_first = self.which == Which::Picture && around.sign.before.is_none();
                let sound = around.sign.after.filter(|_| is_first);
                let sound = sound.map(|sound| sound.time);
                let is_between = |sound: u64| in_order(time, sound, next) && !follows(sound, next);
                let is_short = until <= MINUTE && (is_first || !is_next_near);
                if until > 0 && (is_near || is_short || sound.is_some_and(is_between)) {
                    true
                } else if is_near != is_next_near {
                    is_near
                } else {
                    around.over || follows(time, after?) || !follows(next, after?)
                }
            }
            (Some(at), None) => {
                let other = line.heard[1 - self.which as usize];
                self.holds_at_the_end(at, around, other.map(|other| other.time))
            }
            (Some(at), Some(next)) => {
                // How far the next is from where it is due, if this one is
                // right and if it isn't.
                let step = self.step.unwrap_or(0);
                let late = (distance(at, time) - step).abs();
                let right = (distance(time, next) - lasts.unwrap_or(0)).abs();
                let wrong = (distance(at, next) - step - lasts.unwrap_or(0)).abs();
                // Sound says itself how long it lasts.
                let is_known = self.which == Which::Sound && lasts.is_some();
                if is_known && late > ROUNDING && right > ROUNDING && wrong <= ROUNDING {
                    return Some(false);
                }
                match (follows(at, time), follows(time, next), follows(at, next)) {
                    (true, true, _) | (true, false, false) => true,
                    // Right on time, so it is the next that is wrong. Or that
                    // starts a new clock: with one between them it would come
                    // after the last if the old one went on.
                    (true, false, true) => {
                        let is_beside = around.is_alone() || around.sign.is_near(SECOND);
                        late <= EXACT || (is_next_new && distance(at, next) <= 0 && is_beside)
                    }
                    (false, true, false) => true,
                    (false, true, true) => right <= wrong || is_new(at),
                    // Both far from this one and near each other. Among
                    // pictures that stand long, the next may be the wrong one.
                    // Or a clock starts anew here, and this one stands so
                    // long that the next comes to be near the old place.
                    (false, false, true) => is_new(at) || self.is_still(at, around),
                    (false, false, false) if is_near || in_order(at, time, next) => true,
                    (false, false, false) => self.holds_far_from_all(at, next, around)?,
                }
            }
        })
    }

    /// Whether a time far from the last that holds is that of a picture after
    /// one that stood long: that is the pace, or the sound went there too.
    fn is_still(&self, at: u64, around: &Around) -> bool {
        let time = around.time;
        let step = distance(at, time);
        let is_nearer = |other: u64| {
            let off = distance(other, time).abs();
            off <= NEAR && off < distance(other, at).abs()
        };
        let went_there = !around.is_alone() && around.sign.others().all(is_nearer);
        self.which == Which::Picture && step > NEAR && (self.is_paced(step) || went_there)
    }

    /// Whether this is as far as the last two were apart.
    fn is_paced(&self, step: i64) -> bool {
        self.apart
            .is_some_and(|apart| (step - apart).abs() <= ROUNDING)
    }

    /// Whether the last time is right, of the stream or before its clock went
    /// back. `other` is the last time the other stream had.
    fn holds_at_the_end(&self, at: u64, around: &Around, other: Option<u64>) -> bool {
        let time = around.time;
        let step = distance(at, time);
        // Inside a file no time goes back, and sound says how long it lasts.
        let least = match self.which {
            Which::Picture => 0,
            Which::Sound => self.step.unwrap_or(0),
        };
        if !around.is_new_file && step < least - ROUNDING {
            return false;
        }
        let Some(other) = other else {
            return self.is_due(at, time);
        };
        let past = distance(other, time);
        if past.abs() <= SECOND || around.sign.is_near(SECOND) {
            return true;
        }
        let is_as_due =
            |due: Option<i64>| due.is_some_and(|due| (step - due).abs() <= ROUNDING.max(due));
        let is_usual =
            is_as_due(self.step) || (self.which == Which::Picture && is_as_due(self.apart));
        // Where the other stream was when the one before this was new.
        let reached = distance(at, other);
        step >= -ROUNDING
            && (past <= SECOND
                || is_usual
                // The one before has stood for a while, and the other stream
                // is over. This one may come some time after that.
                || (reached > SECOND && past <= MINUTE)
                // The other was over long before.
                || (reached < -SECOND && self.is_due(at, time)))
    }

    /// Whether a time is right that is far from both its neighbours, not
    /// between them and not near the other stream. A clock starts anew here,
    /// or this time is wrong or the next.
    fn holds_far_from_all(&self, at: u64, next: u64, around: &Around) -> Option<bool> {
        let time = around.time;
        // Without the other stream, one that would be right if a clock starts
        // anew before or after it is taken as right.
        let next_is_new = around
            .next_sign
            .is_some_and(|next| next.file != around.sign.file);
        let starts_anew = around.is_new_file && self.is_due(time, next);
        if around.is_alone() && (starts_anew || (next_is_new && self.is_due(at, time))) {
            return Some(true);
        }
        if around.over {
            // One of the two that goes on from the last, if one does.
            return Some(distance(at, time) > 0 && distance(at, next) < 0);
        }
        let after = around.after?;
        if in_order(at, time, after) && in_order(at, next, after) {
            // Either would do, and they are the wrong way round.
            return Some(!self.is_paced(distance(at, next) / 2));
        }
        Some(follows(time, after) || in_order(at, time, after))
    }

    /// Whether one time may come next after another, by nothing but how far
    /// apart they are. Pictures may stand still, and sound does not.
    fn is_due(&self, from: u64, to: u64) -> bool {
        let most = match self.which {
            Which::Picture => MINUTE.max(self.apart.unwrap_or(0).saturating_mul(2)),
            Which::Sound => NEAR,
        };
        (-ROUNDING..=most).contains(&distance(from, to))
    }

    /// What the time of a PES packet was before it was damaged, if it was.
    ///
    /// That takes one wrong bit: with it put right, the time is where it is
    /// due, or between its neighbours. A time that no single bit explains is
    /// not damaged but unusual, and `None` has it taken as it is. Only when it
    /// can't be right, because it goes back inside a file or is far from
    /// everything there is, does it count as if there were none.
    fn mended(&self, around: &Around, line: &Line) -> Option<Mended> {
        let usual = self.usual_place(around, line);
        if let Some(time) = self.restored(usual, around, line) {
            return Some(Mended::At(time));
        }
        if self.bounds(around, line).has(around.time) && !self.is_lost(around, line) {
            return None;
        }
        // Sound that fills a hole is what was there. Otherwise nothing says
        // which side of the hole it is on.
        let fills = |time: u64| {
            let due = around.lasts_until_next();
            self.at.is_some() && !around.is_new_file && due.is_some_and(|due| fits(due, time))
        };
        let is_known = |time: &u64| self.which == Which::Picture || fills(*time);
        let place = usual.filter(is_known);
        Some(place.map_or(Mended::Nowhere, Mended::Follows))
    }

    /// Whether a time is nowhere near its neighbours, nor any time the other
    /// stream has around it.
    fn is_lost(&self, around: &Around, line: &Line) -> bool {
        let other = match self.which {
            Which::Picture => Which::Sound,
            Which::Sound => Which::Picture,
        };
        let file = around.sign.file;
        let is_near = |from: u64| distance(from, around.time).abs() <= MINUTE;
        !around.is_alone()
            && !self.at.is_some_and(is_near)
            && !around.next.is_some_and(is_near)
            && !line.covers(other, file, |other| other.has(around.time, MINUTE))
    }

    /// The time with the one bit put right that brings it where it belongs.
    /// Where there are several, that is the one that is closest to a place where
    /// it is due.
    fn restored(&self, usual: Option<u64>, around: &Around, line: &Line) -> Option<u64> {
        let bounds = self.bounds(around, line);
        // Between two neighbours any place will do. It is not between them.
        let is_told = bounds.is_closed() && !bounds.has(around.time);
        let opens = self.opens(around, line);
        let due = self.at.zip(self.step).map(|(at, step)| moved(at, step));
        let dues = [usual, opens, due];
        let off = |time: u64| {
            let dues = dues.iter().flatten();
            dues.map(|due| distance(*due, time).abs()).min()
        };
        let other = match self.which {
            Which::Picture => Which::Sound,
            Which::Sound => Which::Picture,
        };
        let is_with_other =
            |time| line.covers(other, around.sign.file, |other| other.has(time, ROUNDING));
        // A picture that the next follows on from is not taken away from it. Then
        // it is the sound that is wrong.
        let next = around.next.filter(|_| self.which == Which::Picture);
        let leads = |time| {
            let next = next.map(|next| distance(time, next));
            next.is_some_and(|until| (0..=AHEAD).contains(&until))
        };
        let is_led = leads(around.time);
        // Nor is a picture that is where the sound is taken away from that.
        let is_beside = self.which == Which::Picture && !is_told && is_with_other(around.time);
        // In a long piece almost any bit that is worth much leads to somewhere
        // among the times of the other stream. That explains nothing when this
        // time is no worse: between its neighbours, and not far from those.
        let is_out = !bounds.has(around.time)
            || !line.covers(other, around.sign.file, |other| {
                other.has(around.time, MINUTE)
            });
        let flipped = (0..33).filter_map(|bit| {
            let worth = 1_i64 << bit;
            let time = around.time ^ (1 << bit);
            let off = off(time)?;
            // The more it moves, the less likely it is that it ends up near a
            // place by chance.
            let is_due = is_told
                || off <= (worth / SHARE).max(SAME)
                || (worth > NEAR && is_out && is_with_other(time));
            let is_apart = (is_led && !leads(time)) || (is_beside && !is_with_other(time));
            (bounds.has(time) && is_due && !is_apart).then_some((off, time))
        });
        Some(flipped.min()?.1)
    }

    /// When the other stream starts in the file of this one, if a clock may
    /// start there.
    fn opens(&self, around: &Around, line: &Line) -> Option<u64> {
        let is_first = self.at.is_none() || around.is_new_file;
        let file = around.sign.file;
        match self.which {
            _ if !is_first => None,
            Which::Picture => Some(line.span(Which::Sound, file)?.first),
            Which::Sound => Some(line.span(Which::Picture, file)?.opens()),
        }
    }

    /// Between which times this one has to be: inside a file they only go
    /// forward.
    fn bounds(&self, around: &Around, line: &Line) -> Bounds {
        let file = around.sign.file;
        let goes_on = |from, to| match self.which {
            Which::Picture => line.link(Which::Sound, from, to) == Link::On,
            Which::Sound => from == to,
        };
        let is_told = self.which == Which::Picture && self.is_out_of_turn(around, line);
        let next = around.next_sign;
        let next = next.filter(|next| is_told || goes_on(file, next.file));
        let last = self.at.filter(|_| is_told || goes_on(self.file, file));
        let (before, after) = match self.which {
            Which::Picture => (0, 0),
            Which::Sound => (self.step.unwrap_or(0), around.lasts.unwrap_or(0)),
        };
        let least = last.map(|last| moved(last, before));
        let most = next.map(|next| moved(next.time, -after));
        match least.zip(most) {
            // One of the neighbours is wrong, and nothing says which.
            Some((least, most)) if distance(least, most) < -ROUNDING => Bounds::default(),
            _ => Bounds { least, most },
        }
    }

    /// Where a PES packet belongs as far as its neighbours say, whatever its own
    /// time is.
    fn usual_place(&self, around: &Around, line: &Line) -> Option<u64> {
        let step = self.step.unwrap_or(USUAL);
        if self.which == Which::Sound {
            // The next one says when this one was, if a clock starts here, or
            // the pictures of its file.
            let begins = match around.is_last_of_file() {
                true if self.at.is_some() && !around.is_new_file => None,
                true => {
                    let [before, after] = self.places(around, line);
                    let opens = self.opens(around, line);
                    before.or(after).or(opens).or(around.lasts_until_next())
                }
                false => around
                    .lasts_until_next()
                    .filter(|begins| self.may_start(around, *begins)),
            };
            if begins.is_some() {
                return begins;
            }
        }
        let far = self
            .at
            .zip(around.next)
            .filter(|(at, next)| self.which == Which::Picture && !follows(*at, *next))
            .and_then(|(at, next)| self.far_from_both(at, next, around));
        // The next one may have a clock of its own, and this one the last's.
        let file = around.sign.file;
        let link = |from, to| line.link(Which::Sound, from, to);
        let is_last = self.which == Which::Picture
            && link(self.file, file) == Link::On
            && (around.next_sign).is_some_and(|next| link(file, next.file) == Link::Back);
        // A clock that went back says that the last time is of no use.
        let is_new = self.which == Which::Picture && link(self.file, file) == Link::Back;
        Some(match (self.at, around.next) {
            (_, Some(next)) if is_new => moved(next, -step),
            (Some(at), Some(_)) if far.is_some() => far.unwrap_or(at),
            (Some(at), None) => moved(at, step),
            (Some(at), _) if is_last => moved(at, step),
            (Some(at), Some(next)) if follows(at, next) => {
                let between = distance(at, next);
                let step = if step < between { step } else { between / 2 };
                moved(at, step.max(1))
            }
            // A clock starts anew where a file does.
            (Some(at), Some(_)) if !around.is_new_file => moved(at, step),
            (_, Some(next)) if self.which == Which::Picture => moved(next, -step),
            // Nothing says how long before the next this sound starts.
            _ => return None,
        })
    }

    /// Gives a PES packet another time than its own.
    fn put(
        &mut self,
        pes: RawPes,
        short: bool,
        mended: Mended,
        around: &Around,
        line: &mut Line,
    ) -> Part<Pes> {
        let (time, is_told) = match mended {
            Mended::At(time) => (time, true),
            Mended::Follows(time) => (time, false),
            Mended::Nowhere => return Part::Break,
        };
        self.goes_to(time, pes.position);
        if self.which == Which::Sound {
            self.step = around.lasts;
            // Without a time it follows on from the sound before it.
            let at = is_told.then(|| line.place(time, pes.position));
            let pes = with(pes, at, at);
            return Part::Pes { pes, short };
        }
        let decode = line.place(time, pes.position);
        // The time it is shown at may be right.
        let show = pes.pts.filter(|_| pes.dts.is_some());
        let show = show.map_or(decode, |raw| time::unwrap(raw, decode));
        let pes = with(pes, Some(show), Some(decode));
        Part::Pes { pes, short }
    }

    /// The time of a picture between two that are far apart, when it is not
    /// right beside one of them: half way when that is the usual pace, or
    /// where the sound was.
    fn far_from_both(&self, at: u64, next: u64, around: &Around) -> Option<u64> {
        let half = distance(at, next) / 2;
        if half > NEAR && self.is_paced(half) {
            return Some(moved(at, half));
        }
        let Sign { before, after, .. } = around.sign;
        // The clock may have started anew with this file.
        let sound = match around.is_new_file {
            true => after.or(before),
            false => before,
        };
        let Some(Heard { time: sound, .. }) = sound else {
            // There is no pace yet either.
            let is_unknown = self.apart.is_none() && !around.is_new_file;
            return (is_unknown && (0..=MINUTE).contains(&half)).then(|| moved(at, half));
        };
        if !in_order(at, sound, next) || follows(at, sound) {
            return None;
        }
        match follows(sound, next) {
            true => Some(moved(next, -self.step.unwrap_or(USUAL))),
            false => Some(sound),
        }
    }
}

/// What becomes of a time that is not taken as it is.
#[derive(Debug, Clone, Copy)]
enum Mended {
    /// It was this before one of its bits was damaged.
    At(u64),
    /// It counts as if there were none, and what has it comes about then: after
    /// the one before it.
    Follows(u64),
    /// Nothing says where it belongs. It is left out.
    Nowhere,
}

/// The times one has to be between, where they are known.
#[derive(Debug, Clone, Copy, Default)]
struct Bounds {
    least: Option<u64>,
    most: Option<u64>,
}

impl Bounds {
    fn is_closed(&self) -> bool {
        self.least.is_some() && self.most.is_some()
    }

    fn has(&self, time: u64) -> bool {
        let is_after = |least| distance(least, time) >= -ROUNDING;
        let is_before = |most| distance(time, most) >= -ROUNDING;
        self.least.is_none_or(is_after) && self.most.is_none_or(is_before)
    }
}

/// What is known of whether a time is right.
enum Told {
    Is(bool),
    /// More when another time has come.
    Later,
    Nothing,
}

/// Whether a time before that of the last picture is the start of a clip whose
/// first picture is decoded long before it is shown. It is shown with the
/// sound of its file then, and no single wrong bit makes its time what it is.
/// A small one has to put it where a picture was `due`: a clock may well go back
/// by a second or two, and there is always a bit that is worth about that.
fn is_early(this: &Sign, at: u64, next: u64, due: Option<u64>, sound: Option<&Span>) -> bool {
    let is_shown = |sound: &Span| {
        let opens = |show: u64| distance(sound.first, show).abs() <= ROUNDING;
        let is_far = !sound.covers(this.time, NEAR);
        this.show
            .is_some_and(|show| opens(show) || (is_far && sound.covers(show, SECOND)))
    };
    let is_flipped = is_one_bit_off(this.time, |time| {
        let is_due = |due: u64| distance(due, time).abs() <= ROUNDING;
        distance(at, time) >= 0
            && distance(time, next) >= 0
            && (distance(this.time, time) > NEAR || due.is_none_or(is_due))
    });
    sound.is_some_and(is_shown) && !is_flipped
}

/// Which of the first two times of a clock is right when they are the wrong
/// way round. `sound` is what the sound had in the file.
fn is_the_right_first(this: &Sign, next: &Sign, sound: Option<&Span>, after: Option<u64>) -> Told {
    let Some(after) = after else {
        return Told::Later;
    };
    // Only this one is where the sound is. The one after them may be by another
    // clock.
    let is_with_sound =
        |sound: &Span| this.is_off(sound.first) <= ROUNDING && !sound.covers(next.time, MINUTE);
    if sound.is_some_and(is_with_sound) {
        return Told::Is(true);
    }
    let fits = |sign: &Sign| distance(sign.time, after) >= 0;
    match (fits(this), fits(next), sound) {
        (true, false, _) => Told::Is(true),
        (false, true, _) => Told::Is(false),
        // The one that is nearer to where the sound starts.
        (true, true, Some(sound)) => Told::Is(this.is_off(sound.first) <= next.is_off(sound.first)),
        _ => Told::Nothing,
    }
}

impl Around {
    /// Whether the next picture comes after one with this time rather than after
    /// one with the other, by how long it is until the one after that. It says
    /// which is right where there is no second sound to do so.
    fn is_paced_from(&self, this: u64, other: u64) -> bool {
        let Some(next) = self.next else {
            return false;
        };
        let pace = self.after.map_or(0, |after| distance(next, after));
        let off = |from: u64| (distance(from, next) - pace).abs();
        off(this) < off(other)
    }

    /// Whether nothing is known of the other stream.
    fn is_alone(&self) -> bool {
        self.sign.others().next().is_none()
    }

    /// Whether the next time is in another file, or there is none.
    fn is_last_of_file(&self) -> bool {
        let next = self.next_sign;
        next.is_none_or(|next| next.file != self.sign.file)
    }

    /// Whether the next sound goes on into the one after it, once that is here.
    fn is_next_right(&self) -> Option<bool> {
        let after = self.after?;
        let ends = self.next.zip(self.next_lasts);
        Some(ends.is_some_and(|(next, lasts)| fits(moved(next, lasts), after)))
    }

    /// When this one would start if it lasted until the next.
    fn lasts_until_next(&self) -> Option<u64> {
        Some(moved(self.next?, -self.lasts?))
    }
}

impl<P> Part<P> {
    fn map<Q>(self, change: impl FnOnce(P) -> Q) -> Part<Q> {
        match self {
            Self::Pes { pes, short } => Part::Pes {
                pes: change(pes),
                short,
            },
            Self::Break => Part::Break,
        }
    }
}

/// A time and what comes after it.
struct Around {
    time: u64,
    sign: Sign,
    next: Option<u64>,
    next_sign: Option<Sign>,
    /// The one after that, if the first two did not suffice.
    after: Option<u64>,
    /// Whether no other will come.
    over: bool,
    /// Whether it is in another file than the last time that holds. Only
    /// between two files can a clock start anew.
    is_new_file: bool,
    /// How long what has this time lasts, where that is known.
    lasts: Option<i64>,
    /// The same of the next, when that is here.
    next_lasts: Option<i64>,
}

/// The time by which PES packets are in order: when their contents are
/// decoded.
fn stated(part: &Part<RawPes>) -> Option<u64> {
    match part {
        Part::Pes { pes, .. } => pes.dts.or(pes.pts),
        Part::Break => None,
    }
}

/// Whether pictures that are so far apart are a film and no slides.
pub(crate) fn is_moving(apart: i64) -> bool {
    apart < SECOND / 2
}

/// Whether one bit is wrong in a time that would be right without that.
fn is_one_bit_off(time: u64, is_right: impl Fn(u64) -> bool) -> bool {
    (0..33).any(|bit| is_right(time ^ (1 << bit)))
}

/// Whether two times are the same but for the rounding of a writer that counts
/// in milliseconds.
fn is_same(a: u64, b: u64) -> bool {
    distance(a, b).abs() <= SAME
}

/// Whether two times of sound are the same but for their rounding.
fn fits(a: u64, b: u64) -> bool {
    distance(a, b).abs() <= ROUNDING
}

/// Whether one time may come next after another.
fn follows(from: u64, to: u64) -> bool {
    (-ROUNDING..=NEAR).contains(&distance(from, to))
}

/// Whether three times come one after the other, however far apart they are.
fn in_order(first: u64, second: u64, third: u64) -> bool {
    [(first, second), (second, third), (first, third)]
        .iter()
        .all(|(from, to)| distance(*from, *to) >= -ROUNDING)
}

fn with(pes: RawPes, show: Option<i64>, decode: Option<i64>) -> Pes {
    Pes {
        payload: pes.payload,
        pts: show,
        dts: decode,
        position: pes.position,
    }
}

/// How far it is from one time to another, the shorter way round.
fn distance(from: u64, to: u64) -> i64 {
    let from = i64::try_from(from).unwrap_or(0);
    time::unwrap(to, from) - from
}

fn moved(time: u64, by: i64) -> u64 {
    let time = i64::try_from(time).unwrap_or(0).saturating_add(by);
    u64::try_from(time.rem_euclid(time::WRAP)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TURN: u64 = time::WRAP as u64;

    /// Where the times of PES packets of one stream end up, counted from the
    /// start of the line. -1 for one without a time and -2 for a break.
    fn placed(which: Which, times: &[u64]) -> Vec<i64> {
        let mut line = Line::default();
        with_line(which, times, &mut line).expect("read")
    }

    fn with_line(which: Which, times: &[u64], line: &mut Line) -> Result<Vec<i64>, String> {
        let mut all = Times::new(which);
        let mut out = Vec::new();
        for time in times {
            let pes = RawPes {
                pts: Some(*time),
                ..RawPes::default()
            };
            let lasts = (which == Which::Sound).then_some(3000);
            all.take(Part::Pes { pes, short: false }, lasts, line, &mut out)?;
        }
        all.settle(None, line, &mut out)?;
        let at = |part: &Part<Pes>| match part {
            Part::Pes { pes, .. } => pes.dts.map_or(-1, |at| at - time::WRAP),
            Part::Break => -2,
        };
        Ok(out.iter().map(at).collect())
    }

    #[test]
    fn times_go_on_over_the_turn_of_the_clock() {
        let times = [TURN - 6000, TURN - 3000, 0, 3000];
        let turn = time::WRAP;
        let want = [turn - 6000, turn - 3000, turn, turn + 3000];
        assert_eq!(placed(Which::Picture, &times), want);
        assert_eq!(placed(Which::Sound, &times), want);
    }

    #[test]
    fn a_time_with_a_wrong_bit_gets_the_place_between_its_neighbours() {
        let right: Vec<u64> = (0..12).map(|number| 1_000_000 + number * 3000).collect();
        for bit in 0..33 {
            for wrong in 0..12 {
                let mut times = right.clone();
                times[wrong] ^= 1 << bit;
                for which in [Which::Picture, Which::Sound] {
                    let got = placed(which, &times);
                    for (number, at) in got.iter().enumerate() {
                        let off = match at {
                            // Sound goes on from the sound before it.
                            -1 => {
                                assert_eq!(which, Which::Sound);
                                // The second also when the first is late by so
                                // little that it isn't noticed.
                                assert!(number == wrong || (number == 1 && wrong == 0));
                                0
                            }
                            at => at - right[number] as i64,
                        };
                        // At the very end nothing comes that could tell, and
                        // nothing came before the start. The last picture may
                        // be one that comes after a while.
                        let allowed = match wrong {
                            11 if number == wrong && which == Which::Picture => MINUTE,
                            0 | 11 if number == wrong => NEAR,
                            _ if number == wrong => ROUNDING + 3000,
                            0 if number == 1 => ROUNDING,
                            _ => 0,
                        };
                        assert!(
                            off.abs() <= allowed,
                            "{which:?}, bit {bit} of {wrong}: {got:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn two_times_that_do_not_agree_are_both_kept() {
        for which in [Which::Picture, Which::Sound] {
            let far = 4_200_000_000;
            assert_eq!(placed(which, &[3000, far])[0], 3000);
            assert_eq!(placed(which, &[3000, far]).len(), 2);
        }
    }

    #[test]
    fn a_wrong_first_time_does_not_count() {
        for bit in 21..33 {
            for which in [Which::Picture, Which::Sound] {
                let got = placed(which, &[1 << bit, 3000, 6000, 9000]);
                assert_eq!(got, [0, 3000, 6000, 9000], "{which:?}, {bit}");
            }
        }
    }

    #[test]
    fn a_time_that_no_single_bit_explains_is_not_moved() {
        // It may be right, so it is.
        let early = [1_000_000, 2_534_000, 2_537_000, 2_540_000];
        let late = [1_000_000, 1_003_000, 1_006_000, 2_640_000];
        for which in [Which::Picture, Which::Sound] {
            for times in [early, late] {
                assert_eq!(placed(which, &times), times.map(|time| time as i64));
            }
        }
        // It goes back inside a file. A picture is then shown before the next,
        // and sound may be from anywhere before that.
        let back = [2_000_000, 3000, 6000, 9000];
        assert_eq!(placed(Which::Picture, &back), [0, 3000, 6000, 9000]);
        assert_eq!(placed(Which::Sound, &back), [-2, 3000, 6000, 9000]);
        // Sound that fills a hole goes on from what is before it.
        let inside = [1_003_000, 1_006_000, 700_000, 1_012_000, 1_015_000];
        let want = [1_003_000, 1_006_000, -1, 1_012_000, 1_015_000];
        assert_eq!(placed(Which::Sound, &inside), want);
        let inside = [1_003_000, 1_006_000, 700_000, 1_032_000, 1_035_000];
        let want = [1_003_000, 1_006_000, -2, 1_032_000, 1_035_000];
        assert_eq!(placed(Which::Sound, &inside), want);
    }

    #[test]
    fn a_jump_that_stays_is_followed() {
        let hours = 4_200_000_000;
        let times = [3000, 6000, hours, hours + 3000, 2 * hours, 2 * hours + 3000];
        for which in [Which::Picture, Which::Sound] {
            let want = times.map(|time| time as i64);
            assert_eq!(placed(which, &times), want, "{which:?}");
            // Back by a little, and by much.
            let times = [900_000, 903_000, 850_000, 853_000, 0, 3000];
            let want = times.map(|time| time as i64);
            assert_eq!(placed(which, &times), want, "{which:?}");
        }
    }

    #[test]
    fn a_wrong_time_beside_a_jump_is_told_from_it() {
        let hour = 324_000_000;
        // The last before the jump, the first after it, and the second.
        for wrong in 1..4 {
            let right = [3000, 6000, hour, hour + 3000, hour + 6000, hour + 9000];
            let mut times = right;
            times[wrong] ^= 1 << 31;
            let mut line = Line::default();
            let (mut all, mut out) = (Times::new(Which::Picture), Vec::new());
            for (number, time) in times.into_iter().enumerate() {
                let pes = RawPes {
                    pts: Some(time),
                    position: u64::from(number > 1),
                    ..RawPes::default()
                };
                let part = Part::Pes { pes, short: false };
                all.take(part, None, &mut line, &mut out).expect("read");
            }
            all.settle(None, &mut line, &mut out).expect("read");
            let at = |part: &Part<Pes>| match part {
                Part::Pes { pes, .. } => pes.dts.map_or(-1, |at| at - time::WRAP),
                Part::Break => -2,
            };
            let got: Vec<i64> = out.iter().map(at).collect();
            assert_eq!(got, right.map(|time| time as i64), "{wrong}");
        }
    }

    #[test]
    fn pictures_may_last_as_long_as_they_like() {
        let times = [0, 9000, 26_100, 27_000, 27_900, 400_000, 403_000, 700_000];
        let want = times.map(|time| time as i64);
        assert_eq!(placed(Which::Picture, &times), want);
    }

    /// Pictures at these seconds, with sound that goes on all the time and is
    /// `ahead` of them in the stream by so many ticks. Returns where they end
    /// up, in ticks.
    fn with_sound(pictures: &[u64], ahead: i64) -> Result<Vec<i64>, String> {
        const LONG: i64 = 13_440;
        // Not at zero, so that there is room for sound ahead of it.
        let start = 10 * SECOND;
        let mut line = Line::default();
        let (mut picture, mut sound) = (Times::new(Which::Picture), Times::new(Which::Sound));
        let (mut out, mut heard) = (Vec::new(), Vec::new());
        let mut at = start;
        let pes = |time: i64| Part::Pes {
            pes: RawPes {
                pts: Some(time as u64),
                ..RawPes::default()
            },
            short: false,
        };
        // A picture is complete when the next one starts.
        let mut open = None;
        for time in pictures.iter().map(|time| *time as i64 + start) {
            while at < time + ahead {
                sound.starts(at as u64, None, 0, &mut line);
                sound.take(pes(at), Some(LONG), &mut line, &mut heard)?;
                at += LONG;
            }
            picture.starts(time as u64, None, 0, &mut line);
            if let Some(open) = open.replace(time) {
                picture.take(pes(open), None, &mut line, &mut out)?;
            }
        }
        for _ in 0..100 {
            sound.starts(at as u64, None, 0, &mut line);
            sound.take(pes(at), Some(LONG), &mut line, &mut heard)?;
            at += LONG;
        }
        picture.take(pes(open.expect("a picture")), None, &mut line, &mut out)?;
        picture.settle(None, &mut line, &mut out)?;
        sound.settle(None, &mut line, &mut heard)?;
        assert_eq!((sound.wrong, picture.wrong), (0, 0));
        let at = |part: &Part<Pes>| match part {
            Part::Pes { pes, .. } => pes.dts.map_or(-1, |at| at - time::WRAP - start),
            Part::Break => -2,
        };
        Ok(out.iter().map(at).collect())
    }

    const STILL: [&[u64]; 9] = [
        // One that stands long, two, and nothing else.
        &[0, 3600, 7200, 1_441_800, 2_525_400, 2_529_000],
        &[0, 3600, 1_441_800, 2_521_800, 3_605_400, 3_609_000],
        &[0, 1_080_000, 2_160_000, 3_240_000, 4_320_000, 5_400_000],
        &[0, 936_000, 1_872_000, 2_808_000, 3_744_000],
        // At the start, at the end, for minutes, and at no steady pace.
        &[0, 2_000_000, 2_003_600],
        &[0, 3600, 2_000_000],
        &[0, 27_000_000, 54_000_000, 81_000_000],
        &[0, 900_001, 27_000_000, 28_800_000, 28_803_600, 33_800_000],
        &[0, 2_000_000],
    ];

    #[test]
    fn times_in_order_hold_however_far_apart_they_are() {
        for times in STILL {
            let want: Vec<i64> = times.iter().map(|time| *time as i64).collect();
            for ahead in [-90_000, -20_000, 0, 20_000, 90_000] {
                assert_eq!(with_sound(times, ahead).as_ref(), Ok(&want), "{ahead}");
            }
            // Without sound the pace has to say it, or a minute be enough.
            assert_eq!(placed(Which::Picture, times), want);
        }
    }

    #[test]
    fn times_in_order_hold_at_any_pace_and_with_sound_that_stops() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut random = |most: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % most
        };
        for run in 0..3000 {
            let mut line = Line::default();
            let [mut picture, mut sound] = [Which::Picture, Which::Sound].map(Times::new);
            let (mut out, mut heard) = (Vec::new(), Vec::new());
            // Both as the stream has them, with the time they come at.
            let mut all = Vec::new();
            let start = 100 * SECOND as u64;
            let mut at = start;
            for _ in 0..2 + random(12) {
                all.push((at as i64, at, Which::Picture));
                let seconds = [0, 0, 0, 1, 9, 11, 30, 200][random(8) as usize];
                at += 3600 + seconds * random(SECOND as u64);
            }
            let ahead = random(2 * SECOND as u64) as i64 - SECOND;
            // The sound stops now and then, starts late or ends early.
            let mut is_on = random(4) > 0;
            for at in (start..at).step_by(13_440) {
                is_on ^= random(100) == 0;
                if is_on {
                    all.push((at as i64 - ahead, at, Which::Sound));
                }
            }
            all.sort_by_key(|(comes, ..)| *comes);
            let of = |which| {
                let of = all.iter().filter(move |(.., of)| *of == which);
                of.map(|(_, at, _)| *at as i64).collect::<Vec<_>>()
            };
            let (pictures, sounds) = (of(Which::Picture), of(Which::Sound));
            // A picture is complete when the next one starts.
            let mut open = None;
            let pes = |time| Part::Pes {
                pes: RawPes {
                    pts: Some(time),
                    ..RawPes::default()
                },
                short: false,
            };
            for (_, time, which) in all {
                if which == Which::Sound {
                    sound.starts(time, None, 0, &mut line);
                    let done = sound.take(pes(time), Some(13_440), &mut line, &mut heard);
                    done.expect("read");
                    continue;
                }
                picture.starts(time, None, 0, &mut line);
                if let Some(open) = open.replace(time) {
                    let done = picture.take(pes(open), None, &mut line, &mut out);
                    done.expect("read");
                }
            }
            picture
                .take(pes(open.expect("one")), None, &mut line, &mut out)
                .expect("read");
            picture.settle(None, &mut line, &mut out).expect("read");
            sound.settle(None, &mut line, &mut heard).expect("read");
            let got = out.iter().map(|part| match part {
                Part::Pes { pes, .. } => pes.dts.map_or(-1, |at| at - time::WRAP),
                Part::Break => -2,
            });
            for (number, (got, want)) in got.zip(&pictures).enumerate() {
                // What can't be told from damage: the first when the second
                // comes more than a minute later, and the last when the sound
                // is over before it. The same goes for the last sound.
                let is_apart = number == 0 && pictures[1] - pictures[0] > MINUTE;
                let is_silent = number + 1 == pictures.len()
                    && sounds.last().is_some_and(|last| last + SECOND < *want);
                let is_same = got == *want || is_apart || is_silent;
                assert!(is_same, "{run}, {number}: {got}, not {want}");
            }
            assert_eq!(out.len(), pictures.len());
            assert!(sound.wrong <= 1, "{run}");
        }
    }

    #[test]
    fn a_clock_may_start_anew_between_pictures_that_are_far_apart() {
        let second = |at: i64| (at * SECOND) as u64;
        for places in [[3600, 0], [0, 3600], [3600, 7200], [7200, 3605]] {
            let mut line = Line::default();
            let (mut all, mut out) = (Times::new(Which::Picture), Vec::new());
            let times = places.map(|from| [0, 12, 24, 36].map(|at| second(from + at)));
            for (number, time) in times.concat().into_iter().enumerate() {
                let pes = RawPes {
                    pts: Some(time),
                    position: number as u64 / 4,
                    ..RawPes::default()
                };
                let part = Part::Pes { pes, short: false };
                all.take(part, None, &mut line, &mut out).expect("read");
            }
            all.settle(None, &mut line, &mut out).expect("read");
            let raw = |part: &Part<Pes>| match part {
                Part::Pes { pes, .. } => pes.dts.map(|at| (at - time::WRAP) as u64),
                Part::Break => None,
            };
            let got: Vec<Option<u64>> = out.iter().map(raw).collect();
            assert_eq!(
                got,
                times.concat().into_iter().map(Some).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn a_wrong_time_among_pictures_that_are_far_apart_is_noticed() {
        let right: Vec<u64> = (1..9).map(|number| number * 1_080_000).collect();
        for bit in 21..33 {
            for wrong in 1..7 {
                let mut times = right.clone();
                times[wrong] ^= 1 << bit;
                // One that lies between its neighbours can't be told.
                if (right[wrong - 1]..right[wrong + 1]).contains(&times[wrong]) {
                    continue;
                }
                // Nor one that is near the picture before those, as long as
                // nothing has said that pictures stand long here.
                if wrong == 2 && follows(right[0], times[2]) {
                    continue;
                }
                let got = placed(Which::Picture, &times);
                let want: Vec<i64> = right.iter().map(|time| *time as i64).collect();
                assert_eq!(got, want, "bit {bit} of {wrong}");
            }
        }
    }

    #[test]
    fn at_the_end_the_other_stream_tells() {
        let hour = 324_000_000;
        let flipped = 9000 ^ (1 << 28);
        // The picture has gone to the new place as well, or has not. Then one
        // bit says when it was, and without that nothing does.
        for (picture, time, last) in [
            (hour + 10_000, hour, hour as i64),
            (9000, flipped, 9000),
            (9000, hour, -2),
        ] {
            let mut line = Line::default();
            line.heard[Which::Picture as usize] = Some(Heard {
                time: picture,
                file: 0,
            });
            let got = with_line(Which::Sound, &[3000, 6000, time], &mut line);
            assert_eq!(got.expect("read"), [3000, 6000, last]);
        }
    }

    #[test]
    fn times_in_another_order_are_refused() {
        // When pictures are shown, for want of when they are decoded.
        let times: Vec<u64> = (0..10)
            .flat_map(|run| [3, 1, 2].map(|at| (run * 3 + at) * 7200))
            .collect();
        let error = with_line(Which::Picture, &times, &mut Line::default()).expect_err("refused");
        assert!(error.contains("back and forth"), "{error}");
    }

    #[test]
    fn what_waits_is_bounded() {
        let mut times = Times::new(Which::Picture);
        let (mut line, mut out) = (Line::default(), Vec::new());
        for number in 0..5000 {
            let pes = RawPes {
                payload: vec![0; 10_000],
                pts: (number == 0).then_some(3000),
                ..RawPes::default()
            };
            let part = Part::Pes { pes, short: false };
            times.take(part, None, &mut line, &mut out).expect("read");
            assert!(times.waiting() <= WAITING.0 + 10_000);
        }
        assert_eq!(out.len(), 5000);
    }
}
