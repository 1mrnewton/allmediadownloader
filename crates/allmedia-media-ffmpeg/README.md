# allmedia-media-ffmpeg

A media backend for `allmedia-media` that runs the ffmpeg a user has
installed, as a separate process. It bundles and downloads nothing.

- **Merge, remux, join, extract, tag.** Streams are copied as they are.
  Audio is converted when a conversion is asked for, and at no other time.
- **A yes is a promise.** `supports` answers from the shape of an operation,
  without a process or a file, and a test carries out every combination that
  gets a yes. Which encoders this ffmpeg has is found once, at the start.
- **Files are files.** A name with a dash in front, a colon, quotes or a line
  break is a name. No shell is involved, and ffmpeg may open local files
  only, so a playlist posing as a video reaches no network.
- **Nothing is left behind.** Output is written beside its place and renamed.
  A cancel, or a dropped future, ends the process and removes the file.
- **Damage is noticed.** ffmpeg copies what it can read of a file and calls
  that a success. So each input is looked through first: a file that is cut
  short, one with a hole in it, and a piece of a stream that is a server's
  "Not Found" are refused by name.
- **Protected media is refused**, with the protection named. This crate has
  no way to decrypt anything.
- **No async runtime.** `run` returns a plain future; a thread of its own
  waits for the process.

## Use

```rust,no_run
use std::sync::Arc;

use allmedia_media::{
    AudioCodec, CancelToken, Container, Input, MediaOp, MediaRouter, NoProgress, Output,
    StreamDesc, VideoCodec,
};
use allmedia_media_ffmpeg::Discovery;

# async fn example() -> Result<(), Box<dyn std::error::Error>> {
// Starts programs and waits for them: not for a thread that must not block.
let backend = Discovery::new().run();
println!("{}", backend.status()); // ffmpeg 8.1.1 at /opt/homebrew/bin/ffmpeg

let video = StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4);
let audio = StreamDesc::audio(AudioCodec::Aac).in_container(Container::M4a);
let op = MediaOp::Merge {
    video: Input::new("clip.video.mp4", vec![video]),
    audio: vec![Input::new("clip.audio.m4a", vec![audio])],
    subtitles: vec![],
    out: Output::new("clip.mp4", Container::Mp4),
};
let router = MediaRouter::new(vec![Arc::new(backend)]);
router.run(op, &NoProgress, CancelToken::new()).await?;
# Ok(())
# }
```

Without ffmpeg there is still a backend. It answers "Needs ffmpeg" to
everything, and a router passes that on.

## Which ffmpeg

A program the caller names, then the folders of `PATH`, then the folders that
package managers install into: an app started from the desktop does not get
the `PATH` of the user's shell. The first one that can be used is taken.

It has to be 4.4 or later, the oldest branch ffmpeg's developers still
publish fixes for. Builds of the development tree have no release number and
are taken as they are.

## What it takes

| Container | Copied into it | Tags | Cover |
|---|---|---|---|
| MP4 | H.264, HEVC, AV1, VP9; AAC, MP3, Opus | yes | yes |
| M4A | AAC | yes | yes |
| WebM | VP9, AV1; Opus, Vorbis | yes | the format has none |
| MKV | all of them, and FLAC | yes | yes |
| MP3 | MP3 | yes | yes |
| Ogg | Opus, Vorbis, FLAC | yes | yes |
| MPEG-TS | H.264, HEVC; AAC, MP3 | the format has none | |
| AAC (raw) | AAC | the format has none | |

Audio is converted to MP3, Opus or AAC. WebVTT, SRT and ASS subtitles go into
MP4, MKV and WebM, in the form each of them uses.

Pieces of a stream, with or without an init piece, are fed to ffmpeg one after
the other, so five hundred of them make no longer a command than two.

## Limits

- Damage is looked for in how a file is put together, not in the pictures and
  the sound. Wrong bytes inside a block of WebM, or in the media of an MP4
  file that is not in fragments, go unnoticed. So does a hole in a single raw
  AAC or MP3 file, and in the kinds of files that have no name here, such as
  FLV and WAV. In raw AAC and MP3 that comes in pieces, each piece is looked
  through.
- The pieces of WebM and Ogg may be cut anywhere. When one of them is
  something else, the error can name the piece after it.
- A recording of a live stream in WebM or MKV that has no length may end in
  the middle of a block. Nothing says how long it was meant to be, so it is
  taken as it is.
- Protection is looked for in MP4, WebM and MKV, MPEG-TS, raw AAC and MP3,
  and Windows Media. In other kinds of files nobody looks.
- Sound that starts more than a minute, or 200 MB, into MPEG-TS is not found,
  and the file is refused for an empty track if the operation names it.
- The clock of a stream may start over at an advertisement. ffmpeg mends that
  in pieces of MPEG-TS, and not in pieces of fragmented MP4.
- When the program named is a script that starts ffmpeg, a cancel ends the
  script, and may leave ffmpeg running. Name ffmpeg itself.

## Tests

`cargo test` needs no ffmpeg. A small stand-in program hangs, floods and
fails on demand.

`cargo test -- --ignored` needs ffmpeg and ffprobe, with the encoders for all
the codecs above. It makes its own short files, runs every operation, and
takes about two minutes.
