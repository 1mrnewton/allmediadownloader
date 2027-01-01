# allmedia-assemble

One download made of several parts, finished by one media operation.

Many sites serve the picture and the sound of a video as two files, or as
streams cut into pieces. This crate downloads all of it at the same time, has
a media backend put it together, and looks like a single download from
outside: one progress, one pause, one record to resume from, one result.

```rust,no_run
use std::sync::Arc;

use allmedia_assemble::{Assembler, Assembly, Finish, Outcome, Part};
use allmedia_engine::{Engine, UrlSource};
use allmedia_media::{AudioCodec, Container, MediaRouter, StreamDesc, VideoCodec};
use allmedia_net::{Net, NetConfig, Url};
use allmedia_stream::StreamRequest;

async fn run(router: Arc<MediaRouter>) -> Result<(), Box<dyn std::error::Error>> {
    let net = Net::new(&NetConfig::default())?;
    let assembler = Assembler::new(Engine::new(net.clone()), net, router);

    // The picture is a stream, the sound a file.
    let playlist = Url::parse("https://example.com/v/720p.m3u8")?;
    let request = StreamRequest::new(playlist).identity("video 42, format hls-720");
    let picture = Part::stream(
        Arc::new(assembler.hls(request)),
        vec![StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4)],
    );
    let sound = Part::file(
        Arc::new(UrlSource::new(Url::parse("https://example.com/v/sound.m4a")?)),
        vec![StreamDesc::audio(AudioCodec::Aac).in_container(Container::M4a)],
    );
    let assembly = Assembly::new(
        vec![picture, sound],
        Finish::Merge { container: Container::Mp4 },
        "/downloads/clip.mp4",
        "/downloads/.work/42",
    );

    // Before anything is downloaded: can the backends do this?
    assembler.check(&assembly)?;

    let handle = assembler.start(assembly, None);
    let control = handle.control(); // progress and pause, from anywhere
    println!("{:?}", control.progress().fraction());
    match handle.wait().await? {
        Outcome::Completed { path, bytes } => println!("{} ({bytes} bytes)", path.display()),
        // Store the record, and give it to `start` to carry on.
        Outcome::Paused(record) => println!("{}", serde_json::to_string(&record)?),
    }
    Ok(())
}
```

## How it works

- **Parts.** A file goes through `allmedia-engine`, a stream through anything
  that implements `StreamFetch`: `HlsStream`, or a track of a `DashStream`. The
  picture and the sound of a DASH stream are two tracks and so two parts. They
  share one `DashStream`, which asks for the manifest once and for a fresh link
  once, so the two always go by the same manifest. The video comes first,
  then the sound. All parts download at the same time and share the engine's
  global speed limit with every other download.
- **Connections.** `options.connections` is the number for the whole assembly.
  A sound file takes a quarter, another file the rest, and the pieces of streams
  take one each as they come free. With one connection the parts take turns.
- **Progress.** The total is the sum of the parts. That of a stream is an
  estimate until the size of its last piece is known, and `estimated` says so.
  Once a twentieth is there, the total is held so that the percentage does not
  fall by more than half a point when an estimate grows. A pause and the record
  keep the total.
- **Room on the disk.** Before the first piece of any stream, and again when an
  estimate grows, the disk is asked for what is missing, the streams once more
  if they are joined before that, and the result. If that does not fit, the
  download ends in `StreamError::NoRoom` with both numbers. No backend lets go
  of an input before its output is complete, so the pieces stay until then.
- **Finish.** A stream's pieces are joined first, then the parts are merged. A
  single part is joined or remuxed straight into the result.
  What a part holds is what the caller said until a media backend has looked
  into it. If it holds something else, the operations are planned again with
  that, and a backend that can't use the part, or calls it damaged, leaves it to
  the next one, unless the router is limited to one. A codec the planned
  container can't hold goes into one of `options.other_containers`, and the
  result gets that one's extension. When nobody could say what a single part holds,
  `options.guessed` lets the finish take the pictures alone, or the sound alone,
  if that is all there is.
- **Picture and sound in step.** The pieces of a DASH track carry times on a
  clock that may start anywhere, and start again with every period of the
  manifest. Before a merge the pieces are laid end to end, with their times set
  to those the manifest gives them in the whole stream, so that each sound
  stays with its picture. That works for fragmented MP4. Tracks of one period
  in other containers are joined like any stream. With several periods, tracks
  whose times can't be told, that were cut at different places, or that go on
  into the next period for more than two samples end in
  `AssembleError::OutOfStep`: there is no file rather than one that is out of
  step. Segments that begin after the end of their period are left out.
  That goes for a track that is saved alone too.
- **Sound without a container.** Pieces of raw AAC or MP3 are laid end to end.
  Beside a picture, raw AAC is made an M4A first, and the time in the tag of
  its first piece says where it begins. A gap or an overlap of more than half a
  second between pieces is logged and left. A joined MP3 gets one index for the
  whole file. One that changes its layout or its rate part-way ends in
  `AssembleError::Changes` if no backend can copy it.
- **Work folder.** Everything lies in the assembly's own work folder until the
  end, and the folder goes with success. `discard` removes it for a download
  that is given up. With `options.keep_note` the folder stays after success,
  empty but for a note about the result: an app that is cut off before it has
  stored the success starts again and gets the same file, and `placed` finds
  that file without a start. It calls `discard`
  once the success is stored.
- **Result.** It is written beside the destination under a temporary name and
  renamed. A file that is already there is left alone, unless
  `options.overwrite` is set.
- **Pause and crash.** The `ResumeRecord` says how far each part is. It is
  checked against the disk, so an old record costs time and never a wrong
  file. A finish that was cut off is done again from the parts, without a
  request. A record from an unknown version starts the download over.
  The work folder says what its parts are. So a start without a record carries
  on with the pieces of an app that was killed before it stored one, and
  `recover` brings a record up to what the folder holds. A run that ends with
  nothing to go on from leaves no work folder.
- **Errors.** One part that fails stops the others, which keep their progress.
  `AssembleError::Part` says which part it was and has the engine's or the
  stream's own error. After an error, the control still gives the record.

## What the caller must know

- Give each stream a stable `StreamRequest::identity`, made of things that
  stay the same (the video, the format). Links are often signed anew, and
  without an identity a fresh link downloads the whole stream again.
- The parts of a start with a record are taken for the ones of the earlier run.
  Before you start with links that somebody else gave you, ask
  `Assembler::holds`: it compares some of what is in the work folder with what
  the links lead to.
- Give every assembly a work folder of its own. A folder with other files in
  it is refused.
- Dropping the handle stops the assembly.
- Put the work folder on the same disk as the destination or not, as you like:
  the result is written beside the destination either way. Both places need
  room for the whole download, and a stream that is joined before a merge, or
  is AAC or MP3 without a container, needs its size once more in the work
  folder. Raw AAC beside a picture needs it twice more for a moment.

## Limits

- In a merge the first part is the video, and each one after it a sound track.
  The tests cover one video and one sound. Choosing formats, subtitles and
  tags are the caller's.
- If a finish fails because every backend calls a part damaged, every new start fails the same
  way. `discard` the work folder to download it again.
- A server that does not support ranges gives a file that starts over after a
  pause.
- Protected streams are refused, not unlocked.

## Tests

`cargo test -p allmedia-assemble` runs against local servers and a backend
that lays its inputs end to end. No network and no media tool is needed.
