# allmedia-subtitles

Subtitle text: WebVTT, SRT and TTML in, one kind of track out, and from there
WebVTT and SRT. And the pieces of a segmented track, as HLS and DASH serve
them, joined into one.

- **No I/O, no async, no dependencies.** You fetch the files; this crate reads
  what you hand it. Text comes in as `&str`, so other encodings are turned into
  that before.
- **WebVTT** by the parser that the [W3C text](https://www.w3.org/TR/webvtt1/)
  defines step by step.
- **SRT** as it is found: comma or dot, no numbers, empty lines in the wrong
  places, `<i>`, `<font>` and `{\an8}`.
- **TTML**, also called DFXP: clock times, frames and ticks, times inside
  times, styles by name.
- **In fragmented MP4**: samples of WebVTT (`wvtt`) and of TTML (`stpp`).
- **Joining**: a cue that is on the screen where the track was cut is in both
  pieces. It becomes one again. `X-TIMESTAMP-MAP` is followed, also when its
  clock starts again.
- **Built for files you do not trust**: it never panics, the work grows only
  with the length of the file, it stops at limits you can set, and one damaged
  mark costs one cue.

## A file

```rust
use allmedia_subtitles::read_webvtt;

let text = "WEBVTT

intro
00:01.000 --> 00:02.500 line:0
<v Ann>Who's <i>there?</i></v>

00:0x.000 --> 00:04.000
Nobody can tell when this is.

00:05.000 --> 00:06.000
R&amp;B
";
let subtitles = read_webvtt(text)?;

let cue = &subtitles.track.cues[0];
assert_eq!((cue.start, cue.end), (1000, 2500));
assert_eq!(cue.text.words(), "Who's there?");
let span = &cue.text.spans()[1];
assert_eq!(span.text, "there?");
assert!(span.style.italic);
assert_eq!(span.speaker.as_deref(), Some("Ann"));

// A damaged cue costs that cue, and you are told.
assert_eq!(subtitles.track.cues.len(), 2);
assert_eq!(subtitles.left_out, 1);
assert_eq!(subtitles.first_left_out.unwrap().to_string(), "line 7");

assert_eq!(
    subtitles.track.to_srt(),
    "1
00:00:01,000 --> 00:00:02,500
Who's <i>there?</i>

2
00:00:05,000 --> 00:00:06,000
R&B
"
);
# Ok::<(), allmedia_subtitles::Error>(())
```

`read_srt` and `read_ttml` do the same for the other two, and
`Track::to_webvtt` writes the other format.

## The pieces of a track

A `Joiner` takes them in their order, each with the time it begins, in
milliseconds from the first picture:

```rust
use allmedia_subtitles::{Clock, Joiner};

// The pictures begin at 900 000 ticks of their own clock.
let mut joiner = Joiner::new(Clock::Hls { first_picture: Some(900_000) });
joiner.push_webvtt(
    "WEBVTT
X-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000

00:04.000 --> 00:06.000
Until the end of the piece,
",
    0,
)?;
joiner.push_webvtt(
    "WEBVTT
X-TIMESTAMP-MAP=MPEGTS:1440000,LOCAL:00:00:00.000

00:00.000 --> 00:01.500
Until the end of the piece,

00:02.000 --> 00:03.000
and on.
",
    6000,
)?;
let track = joiner.finish().track;
assert_eq!(track.cues.len(), 2);
assert_eq!((track.cues[0].start, track.cues[0].end), (4000, 7500));
assert_eq!((track.cues[1].start, track.cues[1].end), (8000, 9000));
# Ok::<(), allmedia_subtitles::Error>(())
```

For MP4, `Mp4Track::read` takes the initialization section and
`Joiner::push_mp4` the pieces. `Joiner::push_ttml` takes documents that are
pieces on their own.

`Clock` says what the times in the pieces mean:

| Clock | The times |
|---|---|
| `Hls` | are tied to the clock of the pictures by `X-TIMESTAMP-MAP`. That clock starts again after 2^33 ticks, so of all the moments a time can mean it is the one closest to its piece |
| `Stream` | go on from piece to piece |
| `Piece` | start again in every piece |
| `StreamOrPiece` | are one of the last two. A DASH manifest does not say which, so the cues decide, all together: read the wrong way, most are not on the screen while their piece is. Behind `Joiner::set_clock`, as in another period, they decide anew |

Two cues are one when they have the same words with the same marks, are in
different pieces, or different samples of one, and overlap or touch. Two such
cues in one piece stay two, also when both are repeated in the next. Two
milliseconds between them are taken for rounding. So a line that is said twice
without a pause, exactly at a cut, becomes one longer cue: nothing in the
pieces tells the two apart.

## What is promised

Whatever is in the file:

- **Nothing panics.**
- **The work grows only with the length** of the file, also when it is made to
  hurt. Twice as many comments that never end are twice the work.
- **A cue that cannot be read is counted** in `left_out`, with the place of the
  first. So is one that has lost all its words.
- **One damaged mark never takes other cues with it.** When the end of a tag, a
  comment or a CDATA section is missing, reading goes on behind its beginning
  or at the next tag. Nothing in a cue reaches past the end of that cue,
  and metadata without its end is over where the next cue begins.

The tests put other signs in the place of every byte of a cue, in all three
formats, and compare the other cues. This is the damage that is not undone,
because the file does not say enough or because a good file would suffer from
it:

| Damage | What becomes of it |
|---|---|
| The word `WEBVTT`, the name of the root element `tt`, or a sign in front of it that becomes a tag | The file is refused as something else, with an error |
| One digit of a time becomes another | The cue is shown at that time |
| The name of a time, like `b?gin`, on a `body`, a `div`, or a `p` whose spans are the cues. Or the beginning of a `body` or `div` with times, like `?div` | It is passed over, and the cues inside count from the wrong moment |
| A `body` or `div` with times has lost a quote or its `>`, or the root with its frame rate | The times of the cues in it cannot be known. All of them are left out, and counted |
| The start tag of a `p` that says when it begins, and whose spans are the cues | The same: its spans are left out, and counted |
| The end of metadata that has an `xmlns` of another language, when the cues behind it have no times of their own | The cues are taken for metadata up to the end of the element around them, and count once |
| The `<` of a span's end tag, when the next span begins before this one is over | The words of the next are shown with this one |
| The end tag of a `div` with times, when what comes next could be inside it: a `p`, a `div` that begins before the other is over, or any when it has no end or stands in a `seq` | What follows counts from the beginning of that `div`, and is left out where that ends |
| The end of a comment between two cues, when words further on have a bare `-->` and no other comment is in between | The cues up to there are taken for the comment |
| A comment inside a comment, which XML forbids | The outer one ends where the inner one begins, and what follows is read |
| `<p` or `</p` in a comment or a CDATA section in a cue, or `<` in a `<?...?>` | The comment, the section or the instruction ends there |
| The beginning of a `div` inside a `div` with times | The end of the inner one is taken for that of the outer, and what follows counts from the wrong moment |
| The number of an SRT cue, when no empty line is in front of it, or when a line break is in it | What is left of it is shown with the cue before |
| In SRT, a line break in the middle of the times, when the cues have no numbers or numbers that do not count on one by one, or in a first cue whose number is not 1 | What is in front of it is shown with the cue before. If it is in the arrow, the words are too, and the cue is not counted. In the first cue they are shown nowhere |
| A word, or a mark that is still a mark | It is shown as it is |

## What is refused, and what is left out

A file is refused when it is something else, and when it passes a limit. In a
`Joiner` nothing is kept of a piece that is refused, and the next one can be
added all the same. The error says which piece it was, and the line or the
byte:

```text
piece 3, line 12: more than 200000 cues
```

This is every refusal:

- **Something else**: a text that does not begin with `WEBVTT`; one that has
  words but no line with two times, read as SRT; one whose first element is not
  `tt`; MP4 without a `moov` or `moof` box, with samples that are larger than
  the piece, or with a box that does not fit into what it is in. So a piece
  whose download broke off is refused, unless it ends exactly between two
  boxes.
- **`X-TIMESTAMP-MAP`** that cannot be read, when the clock is `Hls`.
- **Other tracks**: an initialization section with another kind of track, or
  an encrypted one.
- **The limits**, below.

A cue is left out and counted when its times cannot be read or are in the
wrong order, when a tag with its times is broken, when it is cut off, when a
damaged mark or the line with its times has taken all its words, and in a TTML
file when nothing says when it ends. Words in a WebVTT or TTML file that
belong to no cue count too, once until the next cue, and so does a sample that
is not where the piece says it is.

A cue that has lost only some of its words is kept with the others, and not
counted. In TTML that happens to words inside a broken tag, in a comment
without its end, or in an element with another prefix than the document's own. An element with the right prefix
and a name that TTML does not have is taken for a damaged one, and its words are
read.

## Limits

| `Limits` | By default | Why |
|---|---|---|
| `max_cues` | 200 000 | A film has 1 500 cues, and a day with a new line in every second 86 400. Repeats count |
| `max_cue_bytes` | 16 KiB | Two full lines are a hundred letters, and below 2 KiB with a mark around every one |
| `max_depth` | 64 | Real cues have three or four tags inside each other, and a TTML document adds five elements |
| `max_memory` | 128 MiB | A film takes one. Without it, a text full of short marks grows to twenty times its length |

Two more are fixed. The name of a speaker is cut after 256 bytes
(`Text::MAX_SPEAKER_BYTES`). A cue later than 10^14 milliseconds, three
thousand years, is damaged. The text itself is yours, and so is how much of it
you take from a server.

## What is not kept

- **Where a cue is on the screen**, its colours and its font: settings,
  regions, style sheets, classes, `<font>`, `{\an8}`, and what a TTML document
  says about any of these.
- **The names or numbers of cues**, comments, languages, and TTML metadata,
  who speaks included.
- **Empty lines and spaces at the edges of a line.** They stand for a place on
  the screen, and neither format can write an empty line inside a cue.
- **Karaoke**: the times of single words. The cue stays whole. In a TTML
  paragraph that has no end of its own, spans with times become cues.
- **Ruby** in WebVTT becomes `漢(kan)`.
- **Speakers in SRT**, which has no place for them.

Entities are the ones that WebVTT and XML define, and numbers. Others, like
`&eacute;`, stay as they are written. SRT has no way to write a `<` that is not
a mark, so where one would be taken for a mark `to_srt` writes `&lt;`, and
`read_srt` reads that. In the same way it writes the arrow in a line of words
that would be taken for times, or the first digit of it.

What is written is read back to the same track, for both formats, but for two
things. SRT has no speakers. And `max_cue_bytes` counts a cue as it is written:
`<` takes one byte in a file that has it bare, and four as `&lt;`. So a cue
that is thousands of signs long can be written to a file that is refused with
the limit it was read with, and is read with a higher one.

Pictures as subtitles (PGS, VobSub), CEA-608 inside the pictures, and putting
a track into an MP4 or MKV file are not here.

## Try it

```text
cargo run -p allmedia-subtitles --example subtitles-convert -- srt episode.vtt
```

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
