# allmedia-media-cutlass

A media backend for [`allmedia-media`](../allmedia-media) written on
[Cutlass](https://github.com/1mrnewton/cutlass)'s container crates. It does
the MP4, WebM and Matroska work of a download, turns HLS streams in MPEG-TS
pieces into an MP4, makes raw AAC and MP3 of their sound, puts Opus into Ogg, and
writes titles and covers, in pure Rust with no external program:

| Operation | What it takes | What it writes |
|---|---|---|
| `Merge` | one video file (H.264, HEVC or AV1) and one AAC audio file, each a plain or fragmented MP4 | one plain MP4 |
| `JoinSegments` | the init piece and the fragmented MP4 pieces of an HLS or DASH stream | one plain MP4 (M4A for audio alone) |
| `JoinSegments` | the MPEG-TS pieces of an HLS stream: H.264 or HEVC video, AAC audio, or one of them | one plain MP4 (M4A for the sound alone) |
| `Remux` | an MP4 or M4A file, fragmented or plain, or one MPEG-TS file as above | a plain MP4 or M4A |
| `ExtractAudio` | an MP4 with an AAC track, or a raw AAC file (`.aac`) | that track alone, unconverted, as M4A |
| `Remux` | a raw AAC file | an M4A |
| `ExtractAudio` | an MP4, fragmented or plain, an MPEG-TS file or a raw AAC file, with AAC-LC | its frames as they are, as raw AAC |
| `ExtractAudio` with a conversion to MP3 | the same, with one or two channels | an MP3 |
| `ExtractAudio` to MP3, with a conversion or without | an MP3 file | the same file |
| `Merge` | one video file (VP8, VP9 or AV1) and one audio file (Opus or Vorbis), each WebM or MKV; AV1 also from an MP4 | one WebM or MKV |
| `Merge` | the same and H.264, HEVC and AAC, each from a WebM, MKV or MP4 file | one MKV |
| `JoinSegments` | the pieces of a WebM stream: its description and its clusters | one WebM or MKV |
| `Remux` | a WebM or MKV file; an MP4 with AV1, or for MKV with H.264, HEVC or AAC | a WebM or MKV with an index |
| `ExtractAudio` | a WebM, MKV or MP4 with Opus, Vorbis or AAC | that track alone, unconverted, as WebM or MKV |
| `ExtractAudio`, `Remux`, `JoinSegments` | Opus from a WebM or MKV file, or from its pieces | Ogg, or an MP4 (`Remux` and `JoinSegments`) |
| `ExtractAudio`, `Remux` | an Ogg file with Opus | WebM, MKV or Ogg, and an MP4 (`Remux`) |
| `Merge` | H.264, HEVC or AV1 from an MP4 and Opus from a WebM, MKV or Ogg file | one plain MP4 |
| `Tag` | a finished MP4, M4A or MOV with any media in it, or an MP3 | the same file with a title, an artist, an album, a date, a comment and a JPEG or PNG cover |

But for the MP3 made of AAC, nothing is decoded or encoded; see [Raw AAC and
MP3](#raw-aac-and-mp3). Every sample goes into the output byte for
byte, with two exceptions. The pictures of a transport stream get the form an
MP4 stores them in, which changes the marks between their units and nothing in
them. And parameter sets that HEVC has among its pictures go where
[its name](#the-name-of-hevc) says they are.

```rust
use std::sync::Arc;
use allmedia_media::MediaRouter;
use allmedia_media_cutlass::CutlassBackend;

let router = MediaRouter::new(vec![Arc::new(CutlassBackend::new())]);
assert_eq!(router.names(), ["cutlass"]);
```

Everything else is refused by `supports()` with a reason in plain words,
answered from the operation's shape alone, with no file opened:

| Asked for | Reason given |
|---|---|
| VP9 + Opus into MP4 | `Can't put WebM into an MP4 yet` |
| H.264 into WebM | `WebM can't hold H.264` |
| Opus into an M4A | `M4A can't hold Opus` |
| Anything but Opus into Ogg | `Can't copy Vorbis audio into Ogg yet` |
| MPEG-TS into MKV | `Can't put MPEG-TS into MKV or WebM yet` |
| MP4 pieces into MKV, which are joined into an MP4 first | `Can't join MP4 pieces into MKV or WebM yet` |
| Audio converted to anything but MP3 | `Can't convert audio to Opus yet` |
| Audio converted from anything but AAC | `Can't convert Opus audio yet` |
| MP3 at another bitrate than 32 to 320 kbit/s | `MP3 is made at 32 to 320 kbit/s, not 24` |
| AV1 in MPEG-TS | `Can't copy AV1 video out of MPEG-TS yet` |
| A merge of MPEG-TS files, which are joined first instead | `Can't merge MPEG-TS files yet` |
| The audio track taken out of an MPEG-TS file into an M4A (raw AAC and MP3 are fine) | `Can't take the audio out of MPEG-TS yet` |
| Opus audio in an MP4 | `Can't copy Opus audio yet` |
| Title, artist and cover into a finished WebM, MKV or Ogg file | `Can't write tags into WebM yet` |
| Subtitles | `Can't put subtitles into a file yet` |
| A stream whose codec or container is not known | `The video codec is not known`, `The container of the input is not known` |
| More than one video or audio stream | `Can't put more than one audio track in a file yet` |

## What Cutlass can do today

Each row of the architecture's table of operations (§7.6), checked against
Cutlass at the pinned commit (`2be38c52`, the `development` branch on
2026-12-25).

"Run" means the tests of this crate exercise it. "Read" means the code was
read and nothing was run: the crate is there and has the functions named,
but whether it handles real files from sites is not known.

| Operation | Cutlass crates | State | What was checked |
|---|---|---|---|
| Merge H.264/HEVC/AV1 video + AAC audio → MP4 | `cutlass-isobmff` (reader `IsoBmff`, writer `IsoBmffMux`) | **Ready, done here** | Run. H.264, HEVC and AV1 with AAC, from plain and fragmented inputs. Sample entries read: `avc1`/`avc3`, `hvc1`/`hev1`, `av01`, `mp4a`; written: the same, but `hvc1` for both names of HEVC. Outputs read back sample for sample, and checked with ffprobe and an ffmpeg decode. |
| DASH fMP4 segments → progressive MP4 | `cutlass-isobmff` | **Ready, done here** | Run on an init piece and `moof`+`mdat` pieces laid end to end; the reader takes them as one fragmented file. The fixture's pieces come from an HLS packager; DASH pieces are the same boxes. Not run: pieces cut by byte range from one file whose `sidx` was not downloaded. |
| HLS with fMP4 segments | `cutlass-isobmff` | **Ready, done here** | Run, including a missing piece and pieces from the middle of a stream. |
| Extract audio → M4A (no re-encode) | `cutlass-isobmff` | **Ready, done here** | Run, from plain and fragmented MP4. Writes the `M4A ` brand. |
| Extract audio → raw AAC | `cutlass-adts` (`AdtsMuxer`), `cutlass-aac` (to look at the first frames) | **Ready, done here** | Run, from plain and fragmented MP4, MPEG-TS and raw AAC. AAC-LC with channel layouts 1 to 7 at the thirteen rates of the header; the rest is refused. Frames compared by MD5, and the files read and decoded by ffmpeg. The writer keeps all it is given in memory, so there is a new one for every 32 KiB. |
| Convert audio → MP3 | `cutlass-aac` (decoder), `cutlass-mp3` (`Mp3Encoder`), `cutlass-mp3-container` (`Mp3Mux`) | **Ready, done here** for AAC-LC with one or two channels | Run. Length, place and error against ffmpeg's decoder and encoder. The AAC decoder does not do HE-AAC (SBR, PS) or xHE-AAC, and there is no resampler or downmix among these crates. The MP3 container crate writes one note for Apple's players and measures other tags to skip them; the title is put in here, see [Titles and covers](#titles-and-covers). |
| Opus audio | `cutlass-ogg` (`OggDemux`, `OggMux`), `cutlass-isobmff` (`Opus` entry with `dOps`), `cutlass-matroska` (`A_OPUS`) | **Ready, done here**, but for Opus out of an MP4 | Run. From WebM, MKV and Ogg into all three and into MP4, with one channel and with six. Every packet, the pre-skip and the number of samples compared, and an ffmpeg decode of every output. Copying needs no codec, so `cutlass-opus` is not used and nothing is encoded. See [Opus](#opus). |
| VP9/AV1/VP8 + Opus/Vorbis → WebM/MKV, H.264/HEVC + AAC → MKV | `cutlass-matroska` (`MatroskaDemux`, `MatroskaMux`) | **Ready, done here** | Run. Every pair in the table at the top, from files of ffmpeg with libvpx, SVT-AV1, x264, x265, libopus and its own Vorbis and AAC. Every packet compared, read by ffprobe without a warning, and decoded by ffmpeg to the end. What Cutlass does not write is put in here, see [WebM and Matroska](#webm-and-matroska). No subtitles. |
| HLS with MPEG-TS segments → MP4 | `cutlass-mpegts` (packets, tables, PES, access units), `cutlass-codec` (`avcC`, `hvcC`) | **Ready, done here** | Run. H.264 and HEVC with AAC, with and without B-frames, from ffmpeg's packager with libx264, libx265 and Apple's hardware encoders. Every sample compared with the MP4 the pieces were cut from, and an ffmpeg decode of both. `TsDemux` itself is not used, see [Transport streams](#transport-streams). |
| Embed title/artist/cover art in MP4/M4A | none | **Ready, done here** | Run. Cutlass's writer has a place for a JPEG cover and none for text, so the list is read and written here, in a finished file. Title, artist, album, date, comment, JPEG and PNG, with the description before the media and behind it, read back by ffprobe. See [Titles and covers](#titles-and-covers). |
| Embed subtitles | none | **Missing** | Read. `cutlass-isobmff` has no text sample entry (`tx3g`, `wvtt`, `stpp`), and `cutlass-matroska` lists subtitle tracks as not supported. |

None of these crates depends on an editor, GPU or UI crate. The container
crates depend on `cutlass-codec` and `cutlass-container`; the codecs depend
on `cutlass-decode` and `cutlass-encode`, which depend on `cutlass-codec`.
None of them has a dependency outside Cutlass.

## How Cutlass is depended on

By git, pinned to one commit, in this crate's own manifest:

```toml
cutlass-isobmff = { git = "https://github.com/1mrnewton/cutlass", rev = "2be38c521417c8ac7b59197fe3bfc467929f6f02" }
```

The others come from the same commit in the same way, each with its reason
beside it: `cutlass-mpegts` and `cutlass-codec` for the above,
`cutlass-matroska` and `cutlass-container` for WebM and Matroska, `cutlass-ogg`
for Ogg, `cutlass-adts` for raw AAC, and `cutlass-aac`, `cutlass-mp3`, `cutlass-mp3-container`,
`cutlass-decode` and `cutlass-encode` for MP3. That is twelve Cutlass crates,
all under MIT or Apache-2.0, and nothing from crates.io. The repository can be
fetched without signing in. The first build downloads the whole repository,
about 100 MB, into cargo's own cache; later builds do not.

Because of the git dependency this crate cannot be published to crates.io
(`publish = false`). That changes when the Cutlass crates it needs are
published.

Moving to a newer Cutlass is one commit id: change `rev` in all of them, run the
tests, and run the ignored ones.

## How a run goes

- The copy runs on a thread of its own. The future `run` returns never
  blocks the thread that polls it, and the crate needs no async runtime.
- All inputs are opened and understood before anything is written. An
  input that is missing, of another kind, or not what the operation says
  leaves the output's folder as it was. So does an MP4 that is cut short.
- The output is written to `.<name>.<process>-<n>.part` beside its final
  place and renamed when it is whole. The output may be one of the inputs.
- A cancel is seen between two samples and inside every read. The run
  removes its temporary file and returns `MediaError::Cancelled`. Dropping
  the future does the same.
- Progress is the share of the input bytes read, reported at most ten
  times a second. It never goes back. When a copy has to start over (see
  [Transport streams](#transport-streams)), it runs ahead and waits at 99 %.
- The media is not held in memory, however long a stream is. Only the index
  is, which has an entry for every sample.
- Errors are `MediaError`. Nothing of Cutlass's types leaves the crate.

### What the output keeps

Every sample's bytes, key-frame mark and distance from decode to show, and
their number and order; each track's codec configuration, sample entry code
(for HEVC see [below](#the-name-of-hevc)), timescale, language and colour tags;
how a picture is shown; and the moment every sample is shown.

**How a picture is shown** is what a file says beside its samples: the matrix
that turns or mirrors it, the size it is shown at, the shape of its pixels
(`pasp`) and the part of it that is to be seen (`clap`). A phone writes an
upright video as a sideways picture and such a matrix. Cutlass's writer writes
none of the four, so they are read from the input's description here and put
into the finished file before it gets its name (`src/entry.rs`). That is a
bounded step: only the description is read into memory and written again, and
it is the last box of the file. When a matrix of the file and one of the track
together give numbers that have no room in one, the input is refused.

A transport stream says the shape of the pixels inside its pictures only, and
there it stays. ffprobe and AVFoundation both go by it when there is no `pasp`.

Samples get decode times from zero, because that is what a plain MP4 holds.
A fragmented input may start anywhere, so where each track starts goes into
its edit list. When even the earliest track starts late (pieces from the
middle of a stream, or a stream that begins at ten seconds), all tracks
move up together until it starts at zero; picture and sound keep their
distance.

**What is played of the sound.** An AAC encoder starts with about 2000 samples
that are not part of it and fills up its last frame. Most files say in an edit
what is played. Apple's encoder says it in a note among the tags (`iTunSMPB`)
and writes no edit. In an M4A with that sound alone the note is written again as
it was, still with no edit, so every player does with it what it did with the
input. In an MP4 it becomes an edit, because Apple's reader does not take from a
note there where the sound ends. In Matroska it is `CodecDelay` and
`DiscardPadding`.

**Apple's players need to be told twice** (`src/gapless.rs`). Of AAC in an MP4
they leave out the first 2112 samples, as many as Apple's encoder puts there. Most
others put 1024. An edit does not change that, unless the samples are also marked
as needing the one before them (the boxes `sgpd` and `sbgp`, of the kind `roll`,
with a distance of -1). So every copy that has an edit for its AAC has the marks,
also when the input had the edit without them.

Sound that has no edit gets one beside a picture, for all of it. Nothing in a
transport stream or in many fragmented files says what of the sound is played, and
without the edit it came 48 ms before its picture. Sound on its own that says
nothing is copied as it is, and every player does with the copy what it does with
the input.

This is the place of a click in files made for it, in samples at 44.1 kHz. The
click is sample 17640 of what was encoded. Measured on macOS 27 on 2027-01-01 with
ffmpeg 8.1.1, with `avconvert`, which plays a file the way Apple's players do, and
with `afconvert`, which reads the sound alone:

| Input | Output | ffmpeg, always | Apple, without marks: `avconvert`, `afconvert` | Apple, now: both | The flash of the picture |
|---|---|---|---|---|---|
| ffmpeg's encoder, with an edit | M4A | 17640 | 15528, 16552 | 17640 | |
| the same | MP4 with a picture | 17640 | 15528, 16552 | 17640 | 17640 |
| `afconvert`, with a note | M4A | 17640 | 17640, 17640 | 17640 | |
| the same | MP4 | 17640 | 15528, 17640 | 17640 | |
| the same | MP4 with a picture | 17640 | 15528, 17640 | 17640 | 17640 |
| fragments that say nothing | M4A | 18664 | 16552, 16552 | 16552, as the input | |
| the same | MP4 with a picture | 18664 | 16552, 16552 | 18664 | 17640 |
| MPEG-TS with a picture | MP4 | 18664 | 16552, 16552 | 18664 | 18664 |

The 1024 samples more in the last three rows are the silence of the encoder. The
fragments don't say that it is none of the sound, and in the transport stream the
picture waits for it. `tests/start.rs` of `allmedia-media-parity` asks all three
tools again and allows 32 samples.

The marks are right for AAC-LC with 1, 2, 4, 6 and 8 channels, for HE-AAC and
HE-AAC v2, and for AAC-LD and AAC-ELD: merged with a picture, the click of each was
where its input has it in Apple's players, and 256 to 4224 samples too early
without them. xHE-AAC, Main, LTP and the rest were not measured. They get no marks
and no edit that the input did not ask for.

**Picture and sound that were shown together in an input are shown together
in the output**, within one frame or one packet of sound, however many
files the input came in. The next section says how, and where the limits are.

The layout is `ftyp`, `mdat`, `moov`: the index comes last, which lets the
file be written in one pass whatever its size.

### Picture and sound that were shown together

An input has one clock, and a stream's clock can break only between two of
its pieces. Each piece is a file of its own. So the clock is looked at **once
per file, where the file starts**, from the first time of every track in it
(read from the headers of the file when the copy reaches it) and the time
every track has reached. What is found holds for all tracks and for the whole
file, in whatever order the tracks lie in it:

- **A small step** is rounding: up to 50 ms back, further back when only
  the last sample's length was overstated, or forwards. Every sample keeps
  the time the input gave it. The sample before the step is made shorter or
  longer to fit, so nothing adds up. It is enough that one track goes on like
  this.
- **An overlap in one track only**, of up to a second while another track
  goes on, moves nothing. There is no room for the samples of the overlap, so
  they pass by in an instant, and until they have that track is late.
- **A hole** of up to ten seconds in which no track has a sample is held.
  Everything after it plays at its own time. While a picture that was decoded
  early is still to be shown, there is no hole.
- **A longer jump forwards, or any other jump back**, is a break in the
  clock. It is closed up by one amount for all tracks: the largest that puts
  no track's new samples before the end of its old ones, and no new picture
  before one that is still to be shown. A track that is not in the file is
  moved with the others.

**Inside a file the times are trusted as they are**, a jump forwards
included. A file in which a track starts again (a fragment that starts more
than 50 ms before the start of the track's last sample, or no later than the
track's first in that file) could only be copied out of step. It is refused
by name, and nothing is written. That holds for the single files of a
merge, a remux and an audio extraction too.

The limits of this:

| Input | What happens | Test |
|---|---|---|
| Tracks on clocks of their own: one jumps back, another goes on more than ten seconds away from it | Each goes on from its own end, until their times are near each other again | `tracks_on_clocks_of_their_own_go_their_own_way` in `src/clock.rs` |
| Files that hold one track each, cut at different moments | The first file after a break decides. **What is read until both tracks are past the break is out of step**, by up to its length. Cut at the same moments, they are in step | `files_of_one_track_each_...` in `src/clock.rs` |
| An overlap in one track only | That track is late by up to the overlap while it lasts, and on time again after it | `larger_overlaps_leave_picture_and_sound_in_step` in `tests/timing.rs` |
| A jump forwards inside one file, however long | Held, as the file says | `inside_a_file_the_times_are_trusted` in `src/clock.rs` |
| A clock that starts again inside one file | Refused | `a_file_whose_clock_starts_again_inside_is_refused` in `tests/timing.rs` |

The two files of a merge have a clock each, and neither is corrected.

### The name of HEVC

An MP4 has two names for HEVC (ISO/IEC 14496-15). `hvc1` says that the parameter
sets are in the track's description and nowhere else. `hev1` says that there may
be some among the pictures too. Many sites serve the second, and Apple's players
don't open it: `avconvert` and AVFoundation on macOS 27 refuse a file for the
name alone.

| The parameter sets | Name | What is written |
|---|---|---|
| Stay the same, whatever the input's name is | `hvc1` | In the description, whose lists are marked complete. Those among the pictures are taken out, and one the description did not have is added to it |
| One comes again under its number with other contents | `hev1` | The pictures of an MP4 stay byte for byte as they are; those of a transport stream carry the sets they need |

Zeros behind a set are filling and no part of it, and some writers leave one in
the description or among the pictures. Sets are compared and written without
them, so they do not make a file `hev1`.

The second row is a decision. The description can hold only one of the two, so
`hvc1` would not be true, and players that trust it would decode with the wrong
settings. Such a file plays in ffmpeg and what is built on it, and not in
Apple's players. It is not refused, because without another backend there would
be no file at all. That a set changes is seen only when the change comes, and
the copy then starts over.

### Transport streams

A `.ts` file is read as packets of 188 bytes (also with the 4 bytes in front
or the 16 behind that some have). `src/ts.rs` lists the parts.

**What is taken.** The first program with a picture or sound, and of it the
first H.264 or HEVC stream and the first AAC stream. Timed metadata (ID3) and
everything else is left out. For an M4A only the sound is taken. A stream
that is listed and never has anything in it is left out too.

**A picture or sound that starts late**, in a table after the first, is taken as
well and keeps its place in time. An MP4 needs to know its tracks from the
start. So what the operation says is there is looked for in the later tables
before anything is written, and when something turns up that it did not mention,
the copy starts over and looks through the whole stream first.

**Whether an input is one** is told by its first bytes, and by what the
operation says when those say nothing.

**Where the parameter sets go.**

| The sets (SPS, PPS, VPS) | What is written |
|---|---|
| Stay the same, however often they are repeated | Once, in the track's description |
| One with a number that was not there before | Added to the description |
| One comes again under its number with other contents | The copy starts over. Every key picture then carries the sets it needs, and the description has the first ones |
| Another picture size, colour format or bit depth | Refused, with both sizes in the message: one track can't hold it |

An H.264 track is `avc1` in every case. In the third one the standard has a name
of its own for it, `avc3`, but Apple's players refuse files that have it, and
play this one under the usual name. HEVC goes by the rule below.

**Times.** They have 33 bits and start again from zero after 26.5 hours; a
turn is no break. Which turn a time is of is told by the times of its own piece,
of picture and sound alike, and only for the first of a piece by the piece
before: clips on several clocks may go round the whole circle together. Between
pieces the rule above holds. A frame that starts in one piece and ends in the
next belongs to the first. A picture without a time follows the one before it by
the same step; when pictures are shown in another order than they are stored in,
that can't be told, and the input is refused.

**A time that is wrong**, by a damaged bit for instance, moves nothing but the
picture or the sound it is of. Every PES packet waits for the next one of its
stream, which says whether the clock has gone to a new place or the time was
wrong.

That a time is not where it was due does not make it wrong: a stream may have
gaps, and a gap stays where it was. **A time is replaced only when one flipped
bit explains the difference**, and then by the time without that flip. The first
sound of a stream is due as long before the next one as it lasts itself. When
sound is missing between the two and no single bit accounts for it, the first
keeps its time, and the hole stays behind it. Any other time is believed. Only
one that can't be right, because it goes back inside a piece or is far from
all there is in either stream, counts as if there were none: such a picture
comes after the one before it, and such sound is left out, unless it fills
the hole it is in to the end.

Where the next time is in another piece, which may have a clock of its own, the
pictures of its own piece decide instead: a clip may have all its sound in one
PES packet. The first picture of a clock, when its time is wrong, starts with the
sound of its piece. When it says that it is decoded more than five minutes before
it is shown, one of the two times is wrong, and the one that is near the sound
counts. Less than 50 ms is not noticed, and refuses nothing.

A time to show a picture at is looked at when it is more than a second away from
what is usual, and none of the 16 pictures decoded after it comes that late as
well. It is believed too, unless one bit explains it or it waits for more than
five minutes. When the clock jumps far ahead or back after such a picture, those
that come later say nothing about it, and it is decided there and then. When
the times of the pictures go back and forth all the time, the input is refused.

**Pictures may stand for as long as they like, and the sound may be written long
before them.** An encoder that is given few pictures puts all the sound of a
clip in front of the first one. So where the sound was when a picture was
written says nothing. Inside a piece times only go forward: those that come in
order are right, however far apart they are. The sound says whether the clock
went on between two pieces. The first and the last picture of a clip, which have
a neighbour on one side only, are right when they lie among the times of the
sound that belongs to their piece.

**A slide alone in its piece.** How much of the sound is written before a slide
differs from run to run of one encoder, and sometimes a piece gets none of it.
A slide that comes more than ten seconds after everything before it looks like a
jump of the clock then. So such a piece waits for the next sound. When that goes
on from the last, and the pictures only go forward until then, the clock went on
too, and the slide is shown when it says.

**A first picture that is decoded early.** Encoders that store pictures in
another order than they are shown in have the first one decoded one or two whole
pictures before it is shown. With slides that is half a minute. Picture and
sound of a piece belong together when their first times are near each other,
decoded or shown, and a break between two clips is closed up by when they are
shown, so it leaves no gap. The pictures of the second clip that would have to
be decoded before the end of the first are decoded later, and shown on time.

**In a stream of video alone** nothing says whether a picture stood for long
between two pieces or the clock jumped. So the rule for holes holds there too:
with more than ten seconds between the last picture of one piece and the first
of the next, the gap is closed up, and the picture before it lasts as long as
the one before that in its piece, or a thirtieth of a second. Up to ten seconds,
and inside a piece, every picture stands for as long as it did. Pictures stay in
their order, and none lies before the start of the file.

Damage goes unnoticed, or an unusual stream is taken for a damaged one, in these
cases:

| Case | What happens |
|---|---|
| A clock starts anew between two pieces, and a time right beside that place is wrong by less than ten seconds, or lies between the old clock and the new, or the clip after it has a first picture that is decoded early | It is taken as it is. The rest of the file may be off by about as much, or the input is refused |
| A clip on a clock of its own has all sound of its first piece in one PES packet, and that packet's time is wrong by less than twelve seconds or so | It is taken as it is, and the clip's picture and sound are out of step by as much |
| The same clip, and the time of its first picture is wrong, or that of the packet while the pictures stand for long | Nothing says which of the two is wrong. The first picture may be shown before or after the others by what the bit is worth, or the input is refused |
| Among pictures that stand long, a wrong time still lies between its neighbours, or a picture says it is shown later but before the sound of its clip is over | It is taken as it is. A clip after it starts later by as much as the picture is shown after the end |
| Among pictures that stand long, a wrong time comes after the next one, but before the one after that, and nothing says at what pace they come | It may be taken as it is, and the next one is put after it instead |
| A clip on a clock of its own, such as an advert, is cut in between slides whose sound lies in other pieces than they do | The slides after it may be out of step with their sound, by as long as some of them stand |
| A piece ends early, exactly between two packets, in front of a clip with a count of its own. The cut is inside a picture that moves, all sound of the clip is written before it, and that ends within half a picture of where this one does. It is the last picture of the clip, or one a little before that when the sound ends earlier | That picture is shown in part |
| The same in slides, when the piece has no sound of its own, or that was written so far ahead that it is over with the slide | The slide may be shown in part |
| The same with pictures that move, in the middle of a clip whose sound is written less and less ahead of them, so that it seems to run out at each. Seen only in streams made for a test | That picture is shown in part: in 64 of 10373 cuts, with sound that falls from 0.4 s ahead to nothing |
| A clip whose first picture is decoded early is cut before its sound starts, so that its first piece has pictures alone. That takes a key picture among the first three or so | Picture and sound of that clip may be out of step, by seconds |
| The first picture of slides is decoded early, the time it is shown at is wrong, and the sound of its clip has not started when the next two pictures have | It is shown when it is decoded, and the sound starts after it by as much as that is early |
| There is no sound, and the last picture's time is wrong by up to a minute | It is taken as it is, and the file is longer by as much |
| Two or more bits of one time are wrong | It is believed when it could be right, and the file has the gap that it says. When it can't be, the picture follows the one before it, and the sound is left out |
| Sound is missing right after the first sound of a clock, for exactly as long as one bit is worth, to within a millisecond. With whole frames at 44.1 kHz that takes 46.6 s | The first sound may be taken for the wrong one, and be put right in front of the second |
| Sound is missing for about as long as one bit is worth, to within 50 ms or a 64th of it (1.5 s, 2.9 s, 11.7 s and so on), and only the last PES packet of a clip or of the stream comes after that | It may be put right behind the sound before the hole: a wrong time would look the same |
| A picture waits long to be shown and nothing of the sound says that this is right: the sound is over or away by then, or in PES packets of many seconds of which the next has not come. It is later than usual by what one bit is worth, to within 50 ms or a 64th of it: 1.5 s, 2.9 s, 11.7 s and so on. It may be the last picture of a clip or one in the middle | It is shown right after those before it |
| The sound was away for more than ten seconds and is back in the same piece as a slide that is shown earlier than that by what one bit is worth, to within 50 ms | The slide may be shown when the sound comes back |
| Slides are decoded early, and their sound is away for more than ten seconds at a time. Slides of up to ten seconds stay in step but for a few places of the hole. Those that stand longer have between two pieces no more to go by than pictures alone (see above) | The hole may be closed up, or the input is refused because its times seem to start again inside a piece |
| A clip follows whose clock is behind by less than a second or two, and its pictures go on across the border | That is an overlap in one track only (see above). Some of the sound at the border passes by in an instant |

**What is damaged or missing** is left out, and what follows keeps its time:

| Input | What happens |
|---|---|
| A piece is missing | A hole of up to ten seconds stays, a longer one is closed up, for both tracks alike |
| A piece is cut in the middle, or packets are missing | The picture that is not whole is left out, also when it lies in several PES packets, and one of which nothing says that it is whole. Frames of sound that are whole stay |
| A piece is empty, or has tables only | Passed over |
| A piece has filling behind its packets: one byte over and over, or a few bytes of any kind | Passed over. Nothing is left out |
| A piece has other bytes in it that are no packets | They are passed over, and the picture they are in is left out |
| Bytes are missing from the middle of a packet | It is filled up with what comes behind the hole, and no other packet starts where it ends. It counts as missing with all that is in it, and so do the pictures and the sound it had a part of |
| A piece has no packet at all | Refused: it is something else, such as an error page |
| The first pieces do not start with a key picture | Pictures before the first key picture are left out, sound is not |
| A later piece does not | Copied as it is |

**A piece that ends early, exactly between two packets**, looks like a piece
that is whole. Its last picture is known to be cut when its PES packet says how
long it is, which writers do for small pictures, or when the packets are
counted on through the pieces, which shows at the start of the next one. It
can't be seen, and the picture is written as far as it goes, in the last piece
of a stream, in a stream that counts anew in every piece, and when a multiple of
16 packets is missing, because the count goes to 16. Two streams or tables have
to agree that the count goes on before it is relied on.

**A new clip brings a count of its own**, and that is no loss. Its first packets
are told from those after a loss by two signs of three: the count of a table
does not go on, everything counts from zero, and the clock is at another place,
which is back or more than a minute ahead. The last picture before such a clip
stays, although nothing in its own packets may say that it is whole. That is so
when the last of them has no byte to spare, or two, in about one clip of 90.

When sound of its file comes after such a picture, it is whole. Otherwise the
sound has to be over with it. For pictures that move, that takes two things:

- The sound ends within half a picture of where the picture does. In the middle of
  a clip that happens by chance, so it is not enough.
- The sound ran out. Either it is less ahead of the picture than it was of any
  before in the clip, by more than half a picture, and there were 32 or more. Or
  its last PES packet is in the same piece and shorter than every one that has
  another behind it in its piece. That does not count when all pieces before end
  with sound: many writers, ffmpeg among them, put what they have left of it at
  the end of every piece.

For slides the last PES packet of sound has to start before the slide ends and end
after that, and not all pieces before may end with sound. A slide in a piece with
no sound stays, when there is some in the pieces before.

In all other cases the picture is taken for cut, and left out. So it is when the
stream has no sound, and when pictures move and there is a gap in front of it:
those that are shown there are decoded after it, and are missing.

So a whole picture can still be lost there: it has to fill its last packet, no
sound may come after it, and nothing says that the sound ran out with it. How
often that is, among clips of 71 to 173 pictures that all fill their last packet:

| How the sound is written | Lost |
|---|---|
| By ffmpeg, as long as the pictures | None of 96 |
| By ffmpeg, 0.2 s shorter | 11 of 96, nearly all that end with a picture |
| Ahead by 0.1 s or more, 25 or 30 pictures a second | 2 or 3 of 16 |
| The same by 0.1 s, some pictures decoded early. The sound may be no less ahead of the last than of others | 4 to 10 of 16, and all with one frame in a PES packet at 30 a second |
| Ahead by 0.05 s with one or two frames in a PES packet, 25 or 30 a second | 15 of 16, and all with one frame at 30 a second |
| When it is due, three frames or more in a PES packet, 25 or 30 a second. The last one may be full | Up to 8 of 16 |
| Either way, 60 pictures a second. A frame of sound is longer than one of them | Up to nearly all |
| Shorter than the pictures by 0.2 s, or longer and ahead by more than that | Nearly all |

**A hole that can't be seen.** When the number of bytes that are missing is a
multiple of 188 and they are not whole packets, everything after the hole is
where it should be, and the packet it starts in passes for whole. The same goes
for a hole that reaches into the last packet of a piece: what is left of that
looks like a few bytes behind the packets. The picture or sound in that packet
may then be written with a part of another in it.

**Sound.** AAC frames are taken out of their ADTS headers, which make the
description of the track. HE-AAC (v1 and v2) that is signalled only inside the
stream is copied with it and described as the AAC it is built on; players find
it as they do in the stream (tried with ffmpeg and AVFoundation). A change of
sample rate, channels or profile that lasts is refused. So are channel layouts
that only the stream itself describes, and several blocks in one frame.

**Refused by name:** scrambled packets (a few among clear ones are enough, one
alone is taken for damage), SAMPLE-AES, sound that is MP3, MP2,
AC-3, E-AC-3, Opus or AAC in LATM frames, video that is MPEG-2 or MPEG-4 part 2,
and a stream that changes from one codec to another part-way. The tables have
one word for MP3 and MP2. For what the error says is in the file, the first
frame is asked which it is, because ffmpeg can do more with MP3.

**What a transport stream can't say** is lost before it gets here: the silence
an encoder puts in front of the first sound (one packet, 23 ms at 44.1 kHz) is
heard, and the last packet is not shortened.

**Why not `TsDemux`.** It reads one file, not pieces. It takes a packet counter
that starts again in the next piece for a loss and drops the picture before it,
keeps to the first table of a program, and does not report a change of the
sound's settings or scrambled packets as such. What it is built of is used:
packet headers, tables, the PES assembler and the finder of picture borders.
`write_avc_config` leaves out the four bytes that High profiles add, and
`write_hevc_config` always says 4:2:0 and goes by the profile for the depth;
both are set right here.

### Raw AAC and MP3

`src/audio.rs` has these two. An operation says that a file holds AAC, and not
which kind, how many channels or at what rate. So `supports()` can't promise
more than that much, and the file is looked at **before there is an output**:
its settings and its first 16 frames, because the part that doubles the rate in
HE-AAC may be in the frames alone while the settings say AAC-LC. What can't be
taken comes back as `MediaError::InputUnfit` with the reason, and nothing is
written. The caller then goes on to the next backend, as `allmedia-assemble`
does with every such answer.

| Sound | Raw AAC | MP3 |
|---|---|---|
| AAC-LC, 1 or 2 channels | the frames as they are | decoded and encoded |
| AAC-LC, 3 to 6 or 8 channels | the frames as they are | refused: there is no downmix |
| Channels that the file lays out itself (layout 0) | refused: the header has no word for it | taken if they are one or two |
| 96, 88.2, 64 and 7.35 kHz | as they are | refused: MP3 has no such rate, and there is no resampler |
| A rate that is not in the list of thirteen | refused | refused |
| HE-AAC that says so in its settings | refused | refused |
| HE-AAC that shows in its frames alone | the frames as they are, with all that is in them; players find it as in the input | refused |
| Main, SSR, LTP, xHE-AAC and other kinds | refused | refused |
| Frames of 960 samples, as in digital radio | refused | taken; no file of the kind was tried |
| Fewer than three frames | refused: ffmpeg does not open most such files | taken |

What the frames alone show counts when enough of them do, because a damaged
frame reads like anything, HE-AAC among it: eight in a row with HE-AAC, more than
half of the first 16 with the same thing, or, at the end, at least three and more
than one in eight of all. A stretch that was overwritten with one byte is silence,
unless it is eight frames of an odd byte from 0xC3 to 0xDF, which read as HE-AAC.
So HE-AAC that starts only after the first 16 frames is met in the middle of
the work. The run ends with the same error then, and the temporary file is
removed.

**The bitrate** is the nearest that MP3 has to the one asked for, and constant.
Below 32 kHz MP3 ends at 160 kbit/s. With none asked for it varies, with quality
2 on the scale of LAME, as the ffmpeg backend has it. A file that is MP3 already
is copied whatever bitrate was asked for, with its tags, once every frame of it
was walked through; one that is cut short is refused.

**How long it is.** An MP3 made here lasts as long as the input is played, to
the sample: an MP4's edit list is applied before encoding, and where there is
none, the note Apple's encoder writes in its place (`iTunSMPB`), as long as it
fits the length of the track. The encoder puts 528
samples in front and fills up its last frame, and the header of the file says so
in the two forms there are, Apple's and LAME's. ffmpeg reads the second only
under the name of LAME, so the name in it is `LAME-Cutl` and not the `Cutlass`
that Cutlass's writer puts there. An edit list with several cuts or a changed
speed is refused. Raw AAC has no place for an edit list, so all frames are heard
there, the one an encoder puts in front among them.

A stretch without sound of 50 ms to ten seconds, where a piece of a stream was
lost, is filled with silence in MP3. A longer one is closed up. Raw AAC has no
times, so every one is closed up.

**Damage.** In MP3 a frame that can't be decoded becomes silence of the same
length, and what follows keeps its time. A frame that holds something the decoder
doesn't do is taken for damaged as well while there are few of them. When more
than half of all frames are like that, or all of the first 16, the input is
refused. In raw AAC frames are copied unread, damaged or not, once one of the
first 16 is good; players do with them what they do with the input. A raw file as
an input may start in the middle of a frame, end in one, and have tags between
them. Anything else between two frames is damage, and refused.

**Memory** does not grow with the length, but for the index of an MP4 that is
read. Two hours of sound took 12 MB in all in a debug build, two minutes 7 MB.
**A cancel** is seen before every frame, of which there are 43 a second at
44.1 kHz.

**Speed**, on an Apple silicon Mac that was busy with other work, for ten
minutes of stereo at 44.1 kHz in a release build: 11 to 13 s with the bitrate
left open and 15 to 16 s with 192 kbit/s, 37 to 54 times faster than it plays.
ffmpeg 8.1.1 took 4 to 7 s and 8 s. Raw AAC takes well under a second.

### Opus

Opus is copied, packet for packet, and never decoded or encoded. What has to be
right is what of it is heard (`src/opus.rs`):

- **The start.** An encoder puts some samples in front, mostly 312, that are not
  to be heard (the pre-skip). Every kind of file has them in the settings of the
  track. An MP4 has an edit list as well.
- **The end.** The last packet is filled up. Ogg says how many samples count by the
  position of its last page, WebM with `DiscardPadding`, and an MP4 with the
  length of the last sample and the edit list.
- **The time between.** The times of a WebM are in milliseconds and rounded, those
  of Ogg are exact. A packet says itself how long it is, so that is what is counted,
  and the milliseconds are asked only whether something is missing.

| | |
|---|---|
| A packet or more is missing in a WebM | In an MP4 and a WebM the hole stays where it is. Ogg has no word for one, so that is left to another backend |
| Sound that starts later than the picture | It does so in the output as well. Alone it starts at once |
| A page of an Ogg file is spoiled or missing | Refused: the sum of every page is checked, and they are numbered |
| An Ogg file ends inside a page or a packet | Refused as cut short |
| It ends after a whole page that does not say that it is the last | Left to another backend: a live recording can be like that, and so can half a file |
| Several streams in an Ogg file, side by side or one after the other, or Vorbis in it | Left to another backend |
| The settings name another number of channels than the track in a WebM | Refused as damaged |
| One or two channels, and up to eight in the order that Vorbis has for them (mapping families 0 and 1) | Copied |
| Channels in any other order (families 2, 3 and 255) | Left to another backend |

ffmpeg 8.1.1 plays the last packet of Opus in an MP4 to its end, those of its own
files as well; its ffprobe says the right length.

### Titles and covers

Cutlass's readers pass over what a file says about itself, and its writers have
no place for text. So it is done here (`src/tags.rs`), for five fields, title,
artist, album, date and comment, and a cover:

| File | Where | `Tag` | A copy |
|---|---|---|---|
| MP4, M4A, MOV | `moov/udta/meta/ilst`, the list of iTunes | yes | keeps the fields, and the cover when the file is not sound taken out of another |
| MP3 | ID3v2.3, or 2.4 where the file has that | yes | the same file; one made of AAC gets the fields |
| WebM, MKV | `Tags` | left to another backend | keeps the fields |
| Ogg | `OpusTags` | left to another backend | keeps the fields |

**In a finished file** everything else stays: other items of the list, the note
for gapless playing, every byte of the media. A second time replaces and does not
double. A field that is set to nothing is taken away. In a file with several
lists the old words go from all of them, and the new ones into the first. The old
words in the last 128 bytes of an MP3 (ID3v1) move into its tag where that has
none of their kind. The new file is written beside the old one and takes its
place at the end, like every output.

**Where the media moves** because the description in front of it grows, every
table that says where it is is corrected: `stco`, `co64`, and in fragmented files
`tfhd` and `tfra`. A `stco` whose places get too large for it becomes a `co64`.
Free space behind the description is used first, and then nothing moves.

**What an input says goes into the copy**, from the first input that has a title,
or if none has one, from the first that says anything. ffmpeg asks the first
input alone. The list that has names of any length (`mdta`) is read for this as
well, under the names ffmpeg gives the five fields. Those of Apple's programs
(`com.apple.quicktime.title`) are not, and ffmpeg's copy of an MP4 drops them
too.

**A list may come from anybody.** One that is broken, or has more than 4096
items, is left out, and the file is copied without it. A text goes up to 256 KiB
and a cover to 16 MB. In an Ogg file all words share one page, 65,025 bytes with
their names, and what goes beyond that is cut off, the comment first. A cover
that is larger, or neither JPEG nor PNG by its first bytes, is refused by name.

**`Tag` leaves to another backend:** an MP4 with its words in the list that has
names of any length (`mdta`), and an MP3 with a tag of version 2.2 or one that is
packed. Some programs wrote the size of a frame of 2.4 like one of 2.3: what
follows it says which it is, and where neither leads to another frame, that file
is left as well.

### WebM and Matroska

**What Cutlass's crate can do.** This was read in its code and then run by the
tests here.

| | Reader | Writer |
|---|---|---|
| Codecs | VP8, VP9, AV1, H.264, HEVC, AAC, Opus and Vorbis, and others that are not used here | the same, and in a WebM the five it may hold |
| Clusters | one block at a time, from any `Read + Seek` | new ones, each started at a key frame, after 5 s or after 5 MB |
| Index (`Cues`) | read | written, at the end, with a `SeekHead` that leads there |
| Several packets in one block (lacing) | all four forms | never |
| Decoder settings | as they are | as they are, but none for VP9, and it checks those of AAC, Opus and AV1 |
| Languages | both elements | the older one alone |
| Unknown sizes, as live files have them | segment and clusters | never |
| Encryption | says that a track is packed in a way it can't undo | never |
| Colours, light and screen of HDR | read | written |
| Size on the screen, turning, cropping | the size | not at all |
| Subtitles, tags, chapters, attachments | skipped | a cover, nothing else |

**What is added here.** Cutlass writes the media, the clusters and the index.
It is given settings for each track that are as long as all that is to be said
of it, and into that place goes the true description, with free space behind it
(`src/matroska/room.rs`). So there is room for the light and the screen of HDR,
or for a mesh that a picture lies on, and it is known before the first block.
More than 4 MiB of it is refused there. Out of WebM and MKV the elements that
say how a track is decoded, shown and heard are taken over byte for byte. Out of
an MP4 they are written from its boxes:

| MP4 | Matroska |
|---|---|
| the matrix that turns or mirrors a picture | `Projection`, yaw 180 for a mirror, roll for the turn |
| the shape of its pixels (`pasp`) | `DisplayWidth` and `DisplayHeight`; when that is no whole number of pixels, their ratio in an MKV and the nearest pixel in a WebM, whose guidelines have no ratio |
| colours, light and screen of HDR (`colr`, `clli`, `mdcv`) | `Colour` |
| the edit list of the sound, or the note in its place | `CodecDelay` and `DiscardPadding` |

The files that ffmpeg reads the same from the MP4 and from the output are in
the tests: eight ways a picture may stand, HDR, and wide pixels.

What lies beside the media in each block goes along: how see-through a picture
is, and its light in HDR10+. An MKV has to say in front that there is any
(`MaxBlockAdditionID`), and that the number 4 is HDR10+
(`BlockAdditionMapping`). A WebM never says either, so both are written by what
the blocks turned out to have.

**Times** are counted in milliseconds in the output, as in every WebM. Inside
they are nanoseconds, and each is rounded for itself when it is written. So
none is more than half a millisecond off, and picture and sound can't drift
apart however long the file is. The file starts at zero: what all tracks wait
for at the start is taken off all alike. How long a packet lasts is said where
the input says it and left open where it does not. An MP4 whose sound starts
with the silence of an encoder keeps that silent: ffmpeg 8.1.1 has it played.

**The pieces of a stream** are read each as a file of its own, with the
description in front. The [rule](#picture-and-sound-that-were-shown-together)
for a clock that breaks is that of the MP4 pieces, with the same code: it is
decided once for a piece, for picture and sound together. A clock that goes
back by more than five seconds inside a file, where nothing says why, is
refused. So is a piece that describes its tracks otherwise than the first.

**The silent end of a sound** is taken from the last block of each track, in a
whole file and in every piece, with an index or without, however long the
picture goes on after it (`src/matroska/marks.rs`). It goes to the last packet
of the output as a whole. The end of a piece in the middle can be silent in
Opus alone, as only its packets say how long they are. So where several packets
of Opus share a block, only the last of them is cut, whatever length the block
states.

**Protected media** is recognised by its `ContentEncryption`, before anything
else is asked of the track, and the input refused as protected.

**Memory.** A block or two of each track are held at a time, and those that wait
for the other track. A merge of 527 MB took 16 MB at most
(`tests/matroska_memory.rs`). A picture or sound that is missing for long
makes Cutlass's writer hold up to 64 MiB of the other before it goes on.

**Sound that is over before the picture** keeps its place. There is one
exception: when the last packet of Vorbis or AAC ends with something that is not
to be heard, it is written once it is known to be the last. If more than
64 MiB of picture come after it, it lies behind them, with the right time, and a
player that reads straight on may miss that one packet.

**What is refused, in words:** a picture of which a part is cut off (`clap`)
or that is skewed or stretched by its matrix; packed tracks (zlib and the
like); media that comes before its description, or behind the end that the file
states; two files in one; a file that ends early, also between two clusters; a
piece of a stream that ends inside of one, whatever block that is behind;
pieces of an MP4 stream, and VP9, Opus or Vorbis out of an MP4.

**What can't be seen:** that a piece or a live file is cut short, where it
states no size for what is missing. That is so between two clusters, and
between two blocks of a cluster of unknown size. A piece of no bytes at all is
passed over.

**What is left out without saying:** names and marks of tracks, chapters,
attachments, tags other than [the five](#titles-and-covers) that are carried over, subtitles, and the Dolby Vision settings of an MP4 whose picture
plays without them. When the sound of an MP4 is cut off by more than its last
packet, the packets behind it stay and are heard. What is silent in the middle
of a file stays so in Opus whose blocks state their lengths, and is heard
elsewhere.

**What Cutlass would need** for this to be done without the step at the end,
and for the rest:

- in the writer: the size on the screen, `Projection`, cropping, settings for
  VP9, `CodecDelay` and `SeekPreRoll` as they are, no `DefaultDuration` where
  none is known, `LanguageBCP47`, names and flags, `BlockAdditionMapping`,
  padding inside a stream, the places of colour samples, subtitles
- in the reader: `DisplayUnit`, cropping and `Projection`; an error for a file
  that ends between two elements or has another behind it, which are found here
  by a walk over the outermost elements (`src/matroska/outline.rs`); the
  padding at the end of a file that has no index, and which packets share a
  block (`src/matroska/marks.rs`)

### What it does not carry over, and says so

- **Protected media.** A track with an encrypted sample entry (`encv`,
  `enca`), or a transport stream that is scrambled or encrypted, is recognised and the input refused by name. Nothing here
  decrypts.
- **Dolby Vision** (`dvh1`, `dvhe`): the writer drops its configuration
  box, so it is refused.
- **Edit lists of several cuts or a changed speed** are copied only when no
  track's times had to move; otherwise the input is refused.
- **A track without decoder settings** is refused: the copy could not be
  played.
- **A piece that would hide others** is refused by name, wherever in the
  stream it is: one whose last box does not end where the file does, one with
  an index of its own (`mfra`) that more media follows, and one that is a
  whole MP4 file not in fragments. Cutlass reads the pieces as one file and
  would stop at the first two and pass over the third, without a word. So
  every file's boxes are walked before a join counts as finished.

### What it leaves out without saying

- Tracks that are neither video nor audio: chapters, timecode, metadata.
- For raw AAC and MP3, the language of the sound: neither has a place for it.
- Of what an input says about itself, all but its title, artist, album, date,
  comment and cover. `Tag` leaves everything in the file that it does not
  replace.
- The cover of an input, in a WebM, an MKV or an Ogg file, and in the sound that is
  taken out of a file.

## Tests

```sh
cargo test -p allmedia-media-cutlass
cargo test -p allmedia-media-cutlass --test ffprobe -- --ignored   # needs ffprobe and ffmpeg
cargo test -p allmedia-media-cutlass --test audio_damage -- --ignored  # needs ffprobe
cargo test -p allmedia-media-cutlass --test encoded -- --ignored   # needs ffmpeg with x264 and x265
cargo test -p allmedia-media-cutlass --test fidelity -- --ignored  # the same, and a Mac for a part
cargo test -p allmedia-media-cutlass --test matroska -- --ignored  # needs ffmpeg with libvpx, SVT-AV1, x264, x265 and libopus
cargo test -p allmedia-media-cutlass --test opus --test tags -- --ignored  # needs ffprobe and ffmpeg
cargo test -p allmedia-media-cutlass --test matroska_memory -- --ignored --nocapture  # needs a gigabyte of disk
```

- `tests/conformance.rs` runs the shared harness of `allmedia-media` over
  twenty-six operations and reads every output back with Cutlass's reader: stream
  count, codecs, sample count, every sample's bytes and times, and length
  within a frame.
- `tests/routing.rs`: what is taken, what is refused and why, and a router
  with only this backend planning the MP4 merge on it.
- `tests/audio.rs`: raw AAC and MP3. Frames out of every kind of input, every
  rate and layout, the length of MP3 to the sample and its error against the
  decoded input at eleven rates, holes, damage, what is refused and that no
  file is left then, a cancel, progress. A full disk is ignored by default: it
  attaches a small disk image, on a Mac.
- `tests/audio_damage.rs`: 3000 inputs from fixed seeds, cut off, with other
  bits, with parts missing, or noise. Each gives an error and no file, or a
  file that can be read. The ignored test has ffprobe read them.
- `tests/audio_memory.rs`: two hours of sound through every way there is, in a
  process that grows by less than 16 MiB over what two minutes take.
- `tests/opus.rs`: Opus from and into every kind of file, one after the other,
  with every packet, the pre-skip and the number of samples compared; beside a
  picture, late, with a hole, in pieces; Ogg files cut at the ends of their pages and
  between, with single bytes changed, with pages lost, and with several streams. The
  ignored test has ffmpeg decode them all.
- `tests/tags.rs`: words in several scripts and both kinds of cover in files with
  their description in front and behind, with free space, with 64-bit places, in
  fragments and in MP3; what was there already, a second time, titles that go along
  in a copy, broken lists. The ignored tests have ffprobe read them.
- `tests/tags_memory.rs`: 300 MB of a file, 300 MB of free space, a cover of
  100 MB, 100,000 items and a list with no end, in a process that grows by less
  than 16 MiB.
- `tests/ts.rs`: transport streams. Pieces cut at every packet, slides alone in
  a piece with the sound of theirs in others, clips that end in a packet with no
  room to spare in front of one with a count of its own, or are cut there,
  tables that change, several programs, a picture or sound that starts late,
  holes, damage, packets lost at every place, bytes missing from inside them,
  protection, changed parameter sets, and 300 streams damaged at random. The
  pieces were cut from an MP4 with nothing re-encoded, and every sample is
  compared with that MP4's.
- `tests/memory.rs`: 160 MB of pictures through a process that stays at its
  size.
- `tests/cancel.rs`: a cancel, and a dropped future, in the middle of a
  merge of an input made large at test time, and a cancel in the middle of a
  long transport stream.
- `tests/timing.rs`: streams made from the fixtures by rewriting the decode
  times of their pieces, one file per piece: holes, steps of any size, restarts,
  pieces without one of the tracks, sound that is a constant bit before or after
  the picture, and a thousand random mixtures of these. Each with the picture
  first, the sound first, and each track in a fragment of its own. The distance
  between every picture and every sound of a piece is compared with the input's.
  Then several fragments in one file: exact with a steady clock, refused when it
  starts again. For transport streams: a clock that breaks between pieces or
  turns over, a missing piece, pictures that stand for up to minutes while the
  sound goes on, clips that start with a still picture on a clock of their own,
  sound that is written up to a whole clip before its pictures, first pictures
  that are decoded early, 1500 mixtures of clips at any pace on clocks that
  break anywhere, 1500 of clips with all sound of a piece in one PES packet,
  clips whose clocks go round the whole circle,
  pictures without sound, and single bits changed in the times of pictures and
  sound, also of slides, of a still that opens a clip, of a piece's only
  sound, and of the last pictures before a clock that is far ahead.
- `tests/holes.rs`: sound that is missing from transport streams, behind the
  first sound of the stream and of a clip on another clock, with small and large
  PES packets: a lost packet, holes of any length up to seconds, and 300 joins
  of clips with one stretch of sound taken out. The sound stays where it was,
  and so does the hole. The same for holes of up to 40 s between PES packets
  that are as long, and between slides that are decoded early. Then 800 joins of
  pictures at any times with sound in PES packets of any length, and single bits
  changed in the first sound of a clip and in the time a picture is shown at.
- `tests/edges.rs`: holes, pieces from the middle, bad and mislabelled
  inputs, protected files, existing outputs, progress.
- `tests/fidelity.rs`: pictures turned by 90, 180 and 270 degrees, mirrored, and
  both; pixels of 4:3, 40:33 and 1:2; HEVC under both names, with its sets in
  the description, repeated, only among the pictures, with a zero behind them,
  and changing. Plain, fragmented and in pieces. Sound of Apple's encoder with
  its note, alone and next to a picture. Two more tests need ffmpeg and are ignored by
  default. One has ffmpeg decode HEVC from every kind of input, and on a Mac
  `avconvert` too.
- `tests/ffprobe.rs` (ignored by default) asks ffprobe about each output and
  compares an ffmpeg decode of it with a decode of its inputs. It also checks a
  stream whose times had to be mended, transport streams made on the spot whose
  parameter sets change or whose pictures stand for long, and the description of
  eight colour formats and depths against ffmpeg's.
- `tests/encoded.rs` has x264, with and without pictures stored in another
  order, and x265 encode slides and clips that open with a still picture, and
  joins them in 1580 ways: on one clock, on clocks that go back by 1 to 60
  seconds, beside a moving clip, and with clips that have all their sound in
  one PES packet. It also changes single bits in the times of the first picture
  of such clips. Those tests are ignored by default. Two need no encoder: an
  advert after the first piece of slides, in 216 ways made from the fixtures, and
  one that takes samples away to see that the comparison notices.

- `tests/matroska.rs`: WebM and Matroska. Every merge, remux and extract, with
  the packets, times and descriptions compared; pieces joined, with a clock that
  breaks, a hole, and pieces that are missing, empty, of another stream or cut
  short at any byte; live files, laced blocks, encrypted and packed tracks,
  languages, HDR10, HDR10+, see-through pictures, and sound that is silent at the end,
  also in a shared block.
  The ignored part has ffprobe read merges of what six encoders write, ffmpeg
  decode them, seek in ten minutes of video, and say how a picture is shown.
- `tests/matroska_hostile.rs`: 10,000 files and pieces, cut, changed or made of
  noise from fixed seeds. Each is refused in words or gives a file that is whole.
- `tests/matroska_memory.rs`: 176 MB through a process that stays at its size,
  and ignored by default, 527 MB.

The fixtures in `tests/fixtures` are one second of a test pattern and a
tone, under 100 kB together, in `webm` the same for WebM and MKV, under 47 kB, in `ogg` a tone in Opus, 2 kB, and in `ts` three seconds as an MP4 and as the
transport stream cut from it, under 180 kB. `tests/fixtures/make.sh` says how each was
made. ffmpeg made them; neither the crate nor the tests that run by default
use it. The sound of the audio tests is made while they run, with Cutlass's own
encoder. How it compares with ffmpeg's is tested in
[`allmedia-media-parity`](../allmedia-media-parity).
