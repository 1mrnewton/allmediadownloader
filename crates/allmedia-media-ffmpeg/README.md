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
- **Damage is looked for.** ffmpeg copies what it can read of a file and
  calls that a success. So each input is looked through first. A file that
  ends before it says it does, one with a hole in it, and a piece of a stream
  that is a server's "Not Found" are refused by name. What a format gives no
  way to notice is listed under [Limits](#limits).
- **Protected media is refused**, with the protection named, and one
  protected piece of a stream is enough. This crate has no way to decrypt
  anything.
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
`would_support` tells which operations it would take with one.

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
  the sound. Only Ogg has a checksum for all it holds. Elsewhere a few wrong
  bytes go unnoticed. So does any number of them inside one block of WebM or
  MKV, or one box of media in MP4, in fragments or not.
- A little that makes no sense is not called a hole: up to 1 KB in one place
  in MPEG-TS and between the pages of an Ogg file, up to 1.5 KB in a piece of
  raw AAC or MP3. Whole packets of MPEG-TS and whole frames of raw audio that
  were left out leave no trace that is looked for.
- ffmpeg passes over much of the damage that is not found beforehand, and
  the output has it or goes without that part. At some it stops: at a broken
  header of an AAC frame on its way into MP4 or MKV, for one. Then nothing is
  written, and the damaged input is refused by name. Of the pieces of a
  stream nobody can say which one it was, and the error is ffmpeg's own.
- MPEG-TS and raw AAC and MP3 do not say how long they are. A single file of
  these that is cut short is taken as it is. So is a piece of a stream when
  the cut is exactly between two packets or two frames. A piece of MPEG-TS
  with any other cut is refused. One of raw AAC or MP3 is refused, for a cut
  inside a frame's header too, when the piece after it begins with a frame:
  after the last piece nothing comes that would show it.
- A single raw AAC or MP3 file has to begin with a few sound frames, and the
  rest of it is not looked at beforehand. Nor are the kinds of files that
  have no name here, such as FLV and WAV.
- The pieces of WebM, Ogg and raw audio may be cut anywhere. When one of them
  is something else, the error can name a piece next to it, or one near it
  when they are very short.
- A recording of a live stream in WebM or MKV that has no length may end in
  the middle of a block. Nothing says how long it was meant to be, so it is
  taken as it is.
- Protection is looked for in MP4, WebM and MKV, MPEG-TS, raw AAC and MP3,
  and Windows Media. In other kinds of files nobody looks. It is known by the
  marks these formats have for it. Samples that are encrypted while nothing
  in the file says so can't be told from any others.
- Sound that starts more than a minute, or 200 MB, into MPEG-TS is not found,
  and the file is refused if the operation names it. Sound that the
  operation does not name can be left out when it starts some seconds in.
- What a file holds is read from what ffmpeg prints about it, and ffmpeg
  prints the name of a tag as it is. When a name has line breaks in it and
  its lines read like ffmpeg's own, they are known by their place. A name
  that imitates just what comes next there can't be told from it: the next
  stream by its number, the next input, or a length with a stream and its
  tags behind it. Then a track is missed or taken for another one. A stream
  whose language has a line break in it is missed as well.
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
