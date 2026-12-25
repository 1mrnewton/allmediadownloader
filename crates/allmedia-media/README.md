# allmedia-media

The front of a media pipeline: merging, remuxing, joining stream segments,
extracting audio and tagging, described as data. This crate does none of that
work itself. It defines the operations, the trait a backend implements to
carry them out, and a router that picks the backend.

- **Operations are data.** A `MediaOp` says what should come out (these
  files into that container), never how. It holds no command line and no
  library call, so the code that asks for a merge does not change when the
  thing that merges does.
- **The router picks.** A `MediaRouter` holds backends in order of
  preference and gives each operation to the first that says it can do it.
  Moving a job from one backend to another is a change inside a backend.
- **The question needs no file.** `MediaOp::spec()` is the operation without
  its paths: its kind, the codecs going in, the container coming out. A
  backend answers `supports(&spec)` from that alone, so a quality picker can
  ask "can anything merge VP9 and Opus into WebM?" before a byte is
  downloaded, and show the backends' reasons when the answer is no.
- **No silent fallback.** When the chosen backend fails, the operation
  fails with that backend's error. Another backend is used only when the
  caller names it.

```rust
use allmedia_media::{
    AudioCodec, CancelToken, Container, Input, MediaError, MediaOp, MediaRouter, Output,
    Progress, StreamDesc, VideoCodec,
};

async fn merge(router: &MediaRouter) -> Result<(), MediaError> {
    // What the files hold is known from where they came from; nothing is opened.
    let video = StreamDesc::video(VideoCodec::parse("avc1.640028")).in_container(Container::Mp4);
    let audio = StreamDesc::audio(AudioCodec::parse("mp4a.40.2")).in_container(Container::M4a);
    let op = MediaOp::Merge {
        video: Input::new("clip.video.mp4", vec![video]),
        audio: vec![Input::new("clip.audio.m4a", vec![audio])],
        subtitles: vec![],
        out: Output::new("clip.mp4", Container::Mp4),
    };

    // Ask first. This reads no file, so it can be asked before the download.
    let backend = router.plan(&op.spec())?;
    println!("{} will {}", backend.name(), op.spec());

    let cancel = CancelToken::new(); // keep a clone to stop the work
    let show = |progress: Progress| println!("{progress:?}");
    let done = router.run(op, &show, cancel).await?;
    println!("wrote {}", done.path.display());
    Ok(())
}
```

## What is here

| | |
|---|---|
| `MediaOp`, `OpSpec`, `OpKind` | The five operations (`Merge`, `Remux`, `JoinSegments`, `ExtractAudio`, `Tag`) and their paths-free shape |
| `Input`, `Output`, `SubtitleInput`, `AudioTarget`, `Tags` | What an operation works on |
| `StreamDesc`, `Codec`, `VideoCodec`, `AudioCodec`, `Container`, `SubtitleFormat` | What a stream is, in this crate's own names, read from what sites and manifests write (`avc1.64001F`, `mp4a.40.2`, `h265`, a file extension). What is not recognised stays unknown; nothing is guessed |
| `MediaBackend`, `Support`, `MediaOutput` | The trait a backend implements, and the contract it keeps |
| `MediaRouter` | Preference order, `plan`, `run`, and an override that limits it to one backend by name |
| `ProgressSink`, `Progress`, `CancelToken` | How a run reports and how it is stopped |
| `MediaError`, `Unsupported`, `Refusal` | Why an operation did not happen, with every backend's reason |
| `conformance` | Checks every backend must pass; see below |

The crate depends on `allmedia-types` for the media model and on nothing
else. It needs no async runtime: `run` returns a plain boxed future and the
cancel token is written with the standard library, so a backend and its
caller can use whichever runtime they like.

## Writing a backend

Implement `MediaBackend` in a crate of its own. Whatever it is built on
stays inside that crate. The trait's documentation states the contract in
full; in short:

- `supports` answers from the `OpSpec` alone. It opens no file and starts no
  process.
- `run` writes under a temporary name in the output's folder and renames
  onto the output path only when the file is complete.
- `run` stops promptly when the token is cancelled, and after a cancel or
  an error leaves no partial output.

`examples/plan.rs` builds a router over two toy backends and plans a few
operations: `cargo run -p allmedia-media --example plan`.

## Conformance

`allmedia_media::conformance` is a harness that a backend's tests run. It
takes backends and cases, runs each case on every backend that says it
supports it, and returns a report that prints as a table of case against
backend:

```text
case                  cutlass  ffmpeg
merge H.264 + AAC     pass     pass
merge VP9 + Opus      -        pass
```

What is there:

- The harness, and the checks that follow from the contract and need no
  knowledge of media: a run cancelled before it starts returns `Cancelled`
  and changes nothing; a missing input is reported as `InputMissing` and
  nothing is written; a real run leaves the output it was asked for, not
  empty, at the path and in the container asked for, with no temporary file
  or folder left and no input touched.
- A place for each case's own check of the finished output.

What is not there yet:

- Fixture media and the list of cases. They come with the first backend.
- Checks that read media: stream count, codecs, duration, payload bytes.
  They belong in the cases' own checks, written with the fixtures.
- A cancel in the middle of a run. When it lands depends on timing, so
  each backend tests that itself.

## Not in this crate

Backends, and the HLS and DASH fetchers that produce the segments
`JoinSegments` joins.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
