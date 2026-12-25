# allmedia-media-cutlass

A media backend for [`allmedia-media`](../allmedia-media) written on
[Cutlass](https://github.com/1mrnewton/cutlass)'s container crates. It does
the MP4 work of a download in pure Rust, with no external program:

| Operation | What it takes | What it writes |
|---|---|---|
| `Merge` | one video file (H.264, HEVC or AV1) and one AAC audio file, each a plain or fragmented MP4 | one plain MP4 |
| `JoinSegments` | the init piece and the fragmented MP4 pieces of an HLS or DASH stream | one plain MP4 (M4A for audio alone) |
| `Remux` | an MP4 or M4A file, fragmented or plain | a plain MP4 or M4A |
| `ExtractAudio` | an MP4 with an AAC track | that track alone, unconverted, as M4A |

Nothing is decoded or encoded. Every sample goes into the output byte for
byte.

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
| VP9 + Opus into WebM | `Can't write WebM yet` |
| Audio converted to MP3 | `Can't convert audio to MP3 yet` |
| MPEG-TS segments into MP4 | `Can't read MPEG-TS yet` |
| Opus audio in an MP4 | `Can't copy Opus audio yet` |
| Title, artist, cover art | `Can't write tags yet` |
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
| Merge H.264/HEVC/AV1 video + AAC audio → MP4 | `cutlass-isobmff` (reader `IsoBmff`, writer `IsoBmffMux`) | **Ready, done here** | Run. H.264, HEVC and AV1 with AAC, from plain and fragmented inputs. Sample entries read and written: `avc1`/`avc3`, `hvc1`/`hev1`, `av01`, `mp4a`. Outputs read back sample for sample, and checked with ffprobe and an ffmpeg decode. |
| DASH fMP4 segments → progressive MP4 | `cutlass-isobmff` | **Ready, done here** | Run on an init piece and `moof`+`mdat` pieces laid end to end; the reader takes them as one fragmented file. The fixture's pieces come from an HLS packager; DASH pieces are the same boxes. Not run: pieces cut by byte range from one file whose `sidx` was not downloaded. |
| HLS with fMP4 segments | `cutlass-isobmff` | **Ready, done here** | Run, including a missing piece and pieces from the middle of a stream. |
| Extract audio → M4A (no re-encode) | `cutlass-isobmff` | **Ready, done here** | Run, from plain and fragmented MP4. Writes the `M4A ` brand. |
| Extract audio → raw AAC | `cutlass-adts` (`AdtsMuxer`, `AdtsDemuxer`, also LATM) | **Partly: in Cutlass, not used here** | Read. The writer frames AAC-LC with channel layouts 1 to 7. It refuses what an ADTS header cannot carry (explicit sample rates, SBR signalling). Depends only on `cutlass-codec` and `cutlass-container`. |
| Convert audio → MP3 | `cutlass-aac` (decoder), `cutlass-mp3` (`Mp3Encoder`), `cutlass-mp3-container` (`Mp3Mux`) | **Partly: in Cutlass, not used here** | Read. All three are in the `development` branch now. The AAC decoder is AAC-LC only: by its own notes it does not do HE-AAC (SBR, PS) or xHE-AAC. No ID3 tag writer was found; the MP3 container crate only measures tags to skip them. |
| Opus audio | `cutlass-opus` (decoder, encoder), `cutlass-ogg` (`OggMux`), `cutlass-isobmff` (`Opus` entry with `dOps`), `cutlass-matroska` (`A_OPUS`) | **Partly: in Cutlass, not used here** | Read. Merged into `development`. Copying Opus needs no codec, only a container: the MP4 reader and writer have the entry, and the writer adds the pre-skip edit. Not run. |
| VP9/AV1 + Opus → WebM/MKV | `cutlass-matroska` (`MatroskaDemux`, `MatroskaMux`) | **Partly: in Cutlass, not used here** | Read. No longer a stub: about 7,000 lines, reads and writes Matroska and WebM, with `V_VP9`, `V_AV1`, `V_MPEG4/ISO/AVC`, `V_MPEGH/ISO/HEVC`, `A_OPUS`, `A_VORBIS`, `A_AAC`. Subtitle tracks are listed as not supported. Not run. |
| HLS with MPEG-TS segments → MP4 | `cutlass-mpegts` (`TsDemux`, `TsMux`) | **Partly: in Cutlass, not used here** | Read. No longer a stub: about 9,500 lines. The reader gives AAC as raw frames with their configuration, which is what an MP4 takes, and H.264 and HEVC as Annex B access units, which is not: an MP4 needs length-prefixed units and an `avcC`/`hvcC` record. `cutlass-codec` has the conversions (`annex_b_to_length`, `write_avc_config`, `write_hevc_config`). Joining the two is work for this crate. Not run. |
| Embed title/artist/cover art in MP4/M4A | `cutlass-isobmff` | **Partly: cover only** | Read. The writer embeds a JPEG cover (`set_cover_art`, `ilst`/`covr`) and reads and writes the `iTunSMPB` gapless note. It writes no text tags: no title, artist, album or date. PNG covers are refused. |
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

It brings in three Cutlass crates (`cutlass-isobmff`, `cutlass-codec`,
`cutlass-container`) and nothing from crates.io. The repository can be
fetched without signing in. The first build downloads the whole repository,
about 100 MB, into cargo's own cache; later builds do not.

Because of the git dependency this crate cannot be published to crates.io
(`publish = false`). That changes when the Cutlass crates it needs are
published.

Moving to a newer Cutlass is one line: change `rev`, run the tests, run the
ignored ffprobe test.

## How a run goes

- The copy runs on a thread of its own. The future `run` returns never
  blocks the thread that polls it, and the crate needs no async runtime.
- All inputs are opened and understood before anything is written. An
  input that is missing, cut short, not MP4, or not what the operation says
  leaves the output's folder as it was.
- The output is written to `.<name>.<process>-<n>.part` beside its final
  place and renamed when it is whole. The output may be one of the inputs.
- A cancel is seen between two samples and inside every read. The run
  removes its temporary file and returns `MediaError::Cancelled`. Dropping
  the future does the same.
- Progress is the share of the input bytes read, reported at most ten
  times a second. It never goes back.
- Errors are `MediaError`. Nothing of Cutlass's types leaves the crate.

### What the output keeps

Every sample's bytes, key-frame mark and distance from decode to show, and
their number and order; each track's codec configuration, sample entry code, timescale,
language and colour tags; and the moment every sample is shown.

Samples get decode times from zero, because that is what a plain MP4 holds.
A fragmented input may start anywhere, so where each track starts goes into
its edit list. When even the earliest track starts late (pieces from the
middle of a stream, or a stream that begins at ten seconds), all tracks
move up together until it starts at zero; picture and sound keep their
distance.

**Picture and sound that were shown together in an input are shown together
in the output**, within one frame or one packet of sound, however many
pieces the input came in. An input has one clock. Where a new piece (a
fragment) starts, what happened to the clock is decided once, from the first
samples of all tracks in the piece, and holds for all of them. So picture and
sound can't end up on different sides of the limits below:

- **Small steps.** A piece often starts a few milliseconds before or after
  the stated end of the one before it. That is rounding. Every sample keeps
  the time the input gave it, and the sample before the step is made
  shorter or longer to fit, down to one tick. What it is too short for is
  taken from the next, so nothing adds up. A step back counts as rounding
  up to 50 ms, or when only the last sample's length was overstated. It is
  enough that one track goes on like this.
- **An overlap in one track only.** When one track steps back by up to a
  second and another goes on where it was, the clock did not break.
  Everything keeps its time, and the samples of the overlap, for which
  there is no room, are still in the file but pass by in an instant. While
  they do, that track is late, by no more than the overlap.
- **A hole** (a piece that is missing) of up to ten seconds is held: the
  sample before it lasts until the next one is due, so everything after it
  plays at its own time. The hole is the stretch in which no track has a
  sample. A track that pauses while another plays on, ends early or starts
  late leaves no hole.
- **A break in the clock**, which is a jump back (to zero, say, when a
  broadcast restarts) or a longer stretch with nothing in it, is closed up
  by one amount of time for all tracks. It is the largest that puts no
  track's new samples before the end of its old ones: one track follows on
  directly, the others are held for the bit they were shorter. A track that
  was away and comes back at a break is moved with the others, whatever time
  it left at.

To decide, the first sample of every track in a piece has to be known. Until
then samples wait in memory: normally one piece of the stream, at most
64 MB. A track that has not come by then counts as starting with the others.

When each track has a piece of its own, the pieces that belong together are
found by file and by time. Pieces from different files are never taken
together. Inside a file, a piece goes with the neighbour that starts nearer to
it, and with the one before it when there is little between them. So the first
piece may have its tracks in another order than the rest, or lack one. One
case can't be told apart: all pieces in one file, one of them without one of
the tracks, and a clock that steps back at the next by just the length of a
piece (50 ms more or less). The wrong two may then be taken together, and
picture and sound are out of step by up to that length, until the clock goes on
or steps by another length.

Two kinds of input are outside this:

- **Tracks on clocks of their own.** When one track jumps back and another
  goes on more than ten seconds away from it, they have no common clock. Each
  goes on from its own end, until their times are near each other again.
- **Pieces that hold one track each, cut at different moments.** Such pieces
  are taken together, one of each track. When a break of one to ten seconds
  falls between two that are taken together, they get one correction although
  they need two. **The pieces around the break are then out of step**, by up
  to the length of the break, and the output has a pause as long. From the
  next piece that starts after the break in both tracks on, picture and
  sound are in step again.

The two files of a merge have a clock each. A break in one is closed up
without looking at the other, so two files that both lack a stretch of
almost exactly ten seconds could still be treated differently.

The layout is `ftyp`, `mdat`, `moov`: the index comes last, which lets the
file be written in one pass whatever its size.

### What it does not carry over, and says so

- **Protected media.** A track with an encrypted sample entry (`encv`,
  `enca`) is recognised and the input refused by name. Nothing here
  decrypts.
- **A picture stored turned.** A phone writes an upright video as a
  sideways picture and a note to turn it. Cutlass's writer does not write
  that note, so such a file is refused, not copied sideways.
- **Dolby Vision** (`dvh1`, `dvhe`): the writer drops its configuration
  box, so it is refused.
- **Edit lists of several cuts or a changed speed** are copied only when no
  track's times had to move; otherwise the input is refused.
- **A track without decoder settings** is refused: the copy could not be
  played.

### What it leaves out without saying

- Tracks that are neither video nor audio: chapters, timecode, metadata.
- Tags and cover art of the input.
- The pixel aspect ratio box (`pasp`). Cutlass neither reads nor writes
  it. Video from sites has square pixels almost always; a file that does
  not will play stretched.

## Tests

```sh
cargo test -p allmedia-media-cutlass
cargo test -p allmedia-media-cutlass --test ffprobe -- --ignored   # needs ffprobe and ffmpeg
```

- `tests/conformance.rs` runs the shared harness of `allmedia-media` over
  ten operations and reads every output back with Cutlass's reader: stream
  count, codecs, sample count, every sample's bytes and times, and length
  within a frame.
- `tests/routing.rs`: what is taken, what is refused and why, and a router
  with only this backend planning the MP4 merge on it.
- `tests/cancel.rs`: a cancel, and a dropped future, in the middle of a
  merge of an input made large at test time.
- `tests/timing.rs`: streams with holes, small and large steps, restarts and
  tracks that are away for a while, made from the fixtures by rewriting the
  decode times of their pieces. Every sample's time in the output is
  compared with the one the input gave it. Steps that put the two tracks on
  either side of a limit, and hundreds of steps of mixed sizes, are checked
  piece by piece, with the picture first, the sound first, and each track in
  a fragment of its own, also when the first piece has its tracks in another
  order or has only one, and with the pieces in files of their own or all in
  one.
- `tests/edges.rs`: holes, pieces from the middle, bad and mislabelled
  inputs, protected and turned files, existing outputs, progress.
- `tests/ffprobe.rs` (ignored by default) asks ffprobe about each output
  and compares an ffmpeg decode of it with a decode of its inputs. It also
  checks a stream whose times had to be mended.

The fixtures in `tests/fixtures` are one second of a test pattern and a
tone, under 100 kB together. `tests/fixtures/make.sh` says how each was
made. ffmpeg made them; neither the crate nor the tests that run by default
use it.
