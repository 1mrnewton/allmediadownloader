# allmedia-engine

A multi-connection HTTP download engine ("download accelerator") for tokio apps.

- **Dynamic segmentation**: a file is split across connections, and a connection
  that finishes early takes half of the largest remaining range, so all of them
  stay busy to the end.
- **Resume across restarts**: `ResumeState` is plain serde data. If the file
  changed on the server (size, ETag, Last-Modified), or the partial file is
  gone or cut short, it starts over instead of producing a corrupt file. The
  state knows the partial file by what is in it (`Marks`): if the bytes at its
  path are another download's, or were edited, that file is left alone and the
  download starts over in a new one beside it. A copy that is put back is gone
  on with. An edit of a few bytes between the marked blocks is not noticed. A
  state without a byte takes only a file without data for its own, so after a
  crash within the first seconds the download starts over beside its old file.
  If the path is yours alone, ask `ResumeState::is_in` first and start without
  the state where it says no: that writes over the old file. It
  also starts over when nothing but the size could tell (see
  [Servers that answer oddly](#servers-that-answer-oddly)).
- **Link refresh**: implement `Source::refresh` and an expired signed URL
  (401/403/410) is replaced mid-download without losing progress. One
  connection tries the fresh link, and the rest follow when it delivers.
- **One file, start to end**: every range response is checked against the
  size, ETag and date of the first one, and asked for with `If-Range` when the
  probe returned a strong ETag. A file replaced in mid-download, or a fresh
  link that leads to another file, ends with `EngineError::FileChanged` rather
  than a mix of two files.
- **Never replaces a file by accident**: if anything is at the destination when
  the download is complete (a file, a folder, a link, also a broken one), it is
  left alone and the download is saved as `name (1).ext`, `name (2).ext`, and so
  on. `Outcome::Completed` says where. Checking the name and taking it is one
  step for the system, so two programs never both get it.
  `DownloadOptions::replace` turns this off; the old file is then replaced, but
  only by the complete new one.
- **One partial file, one download**: `reserve(part_path)` creates the partial
  file while you choose a name, and exactly one of any number of callers, also
  in other processes, gets the path. It stays reserved through pauses, failures
  and restarts.
- **One writer for one partial file**: a download holds a lock on its partial
  file while it writes. A second one for the same path, in the same program or
  another, changes nothing in it and ends with `EngineError::PartialInUse`, so
  that you can choose another name. The lock ends with the process, and is given
  back before the last sync of a pause. After `cancel()` the path can be in use
  for a moment longer (see [Stopping for good](#stopping-for-good)). A file
  system without locks doesn't stop a download. Not on Windows: a lock keeps everybody from reading the file
  there, so only `reserve` keeps downloads apart.
- **A partial file that goes away is noticed early**: every two seconds or so
  (`DownloadOptions::sync_every`) a download looks whether its file is still
  there. If it was deleted, or another file has its place, the download ends
  there and then and the error says so (`EngineError::is_partial_file_gone`).
  The other file stays as it is. On Windows it is known by its length only.
- **Retries count failures in a row**: a connection that keeps breaking but
  keeps delivering is retried until the file is complete; `max_retries`
  failures without a new byte end the download.
- **Headers stay with their origin**: what was given for a link (`Cookie`, a
  token, a `Referer`) is not sent to another origin (scheme, host or port) it
  redirects to, by the first request as little as by those for each range. A
  redirect back does not bring it back. A user name
  and password inside a link (`https://user:password@host/file`) go with
  every request for the file as `Authorization: Basic`, under the same rule,
  and are kept out of addresses, errors and log lines. A login that a
  redirect names is left out of errors and log lines too; it stays in
  `ProbeInfo::url`, which is where the file is fetched from.
- **A connection for each range**, also where the server has HTTP/2, over which
  they would share one. A server with HTTP/2 only is downloaded from with that.
- **Bytes as they are sent**: a `.tar.gz` stays one, also when the server calls
  its packing a `Content-Encoding`. A file that the server packs by itself,
  though it was asked not to, is saved packed under a name that says so
  (`table.csv.gz`, see `ProbeInfo::packed`), so that its size, its ranges and a
  resume are always about the same bytes. A state of a version before that,
  which doesn't say so of its bytes, starts over. From a server that packs each range
  by itself, the file is downloaded without ranges.
- **No file is no empty file**: a `204` or `205` is
  `EngineError::NoContent`, and nothing is saved. A `200` without a byte is an
  empty file.
- **Cookies set on the way** go back to the server that set them, with the
  first request and with those for each range. They are in memory only, for as
  long as the download runs (`allmedia_net::HopCookies`).
- **Safe file names**: `sanitize_filename` gives a name that works on every
  OS, at most 240 bytes, with its extension kept (`.tar.gz`, `.tar.xz`,
  `.tar.zst` and `.tar.bz2` whole). `ProbeInfo::filename` without an extension
  gets the one of the `Content-Type`, for a few types that say what the file
  is, such as `video/mp4`; never for `application/octet-stream` or `text/html`.
- **Adapts to connection caps**: when a server answers extra connections with
  429, 503 or 403, or hangs up on them, it carries on with fewer instead of
  failing.
- **Checks for room on the disk** as soon as the size is known, before the
  partial file is made. `EngineError::DiskFull` holds the bytes needed and the
  bytes free, also when the disk fills up in mid-download. A resume needs room
  only for what is missing. `free_space(path)` tells how much there is. From a
  server without ranges there is no resume, so the partial file is deleted when
  the disk fills up. A reserved one stays, emptied if the disk allows it.
- **Downloads share a host's connections**: the connections one host allows
  (`NetConfig::max_connections_per_host`) are divided evenly between the
  downloads on it. A download that starts gets a connection at once and its
  even part soon after: the others close connections they hold beyond theirs
  at their next chunk, or within a quarter second when none arrives, and
  those ranges stay open to their remaining connections. When a download
  ends, the others grow back. The number can be changed while downloads run
  (`HostLimiter::set_max_per_host`). With more downloads than connections they take
  turns of about two seconds: one that starts then waits until a turn ends,
  and the download that has been without a connection longest goes first. A
  download that cannot resume keeps its connection.
- **Speed limits**: per download and engine-wide, adjustable live. The
  engine-wide limit is divided evenly between the running downloads, whatever
  their number of connections; what one doesn't use goes to the others, and
  together they stay on the limit.
- Pauses within milliseconds, even while connections are still connecting.
- **Two ways to stop**: `pause()` writes what was received, has the disk take it
  and returns the state to go on from. `cancel()` is for a download that is
  removed (see [Stopping for good](#stopping-for-good)).
- Falls back to one connection when the server doesn't support ranges.

```rust
use std::sync::Arc;
use allmedia_engine::{DownloadRequest, Engine, Outcome, UrlSource};
use allmedia_net::{Net, NetConfig, Url};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let engine = Engine::new(Net::new(&NetConfig::default())?);
let source = Arc::new(UrlSource::new(Url::parse("https://example.com/big.iso")?));
let handle = engine.start(DownloadRequest::new(source, "big.iso"));
// handle.progress(), handle.pause(), handle.resume_state() while it runs
match handle.wait().await? {
    Outcome::Completed { bytes, .. } => println!("done, {bytes} bytes"),
    Outcome::Paused(state) => println!("paused, resumable: {}", state.is_some()),
}
# Ok(()) }
```

No global state, no AMD-specific types. Needs a tokio runtime and
[`allmedia-net`](../allmedia-net).

## Stopping for good

`pause()` ends only when the disk has everything, which on a slow one can take
up to a minute, and the partial file is open for that long. When the download
is removed, that is a wait for nothing, and it can keep the folder from being
deleted. `cancel()`, on the handle or on a `DownloadControl`, stops the download
without saving anything:

```rust
# use allmedia_engine::{DownloadHandle, Outcome};
# async fn remove(handle: DownloadHandle, part_path: &std::path::Path) {
handle.cancel();
// `Paused(None)`, or `Completed` if the file was just getting its name.
let ended = handle.wait().await;
let _ = std::fs::remove_file(part_path);
# }
```

- It starts no last sync, waits for none that runs, and drops what was received
  and not yet written.
- It can follow a `pause()` that is still saving, and ends that wait. A `pause()`
  after it changes nothing.
- The file at `part_path` is closed and stays, for the caller to delete, also if
  it was reserved. A partial file that the download had to make beside that one
  it deletes itself, once it has begun to write there. One that an earlier run
  has made (`ResumeState::partial`) can still be there if the cancel came before
  that. Delete that one too if you have such a state and `ResumeState::is_in`
  says that the file is the download's. One that was complete when the cancel
  came, and then couldn't be given its name, stays too, unless it is empty.
- What the system is in the middle of can't be called back, be it a write, a
  sync, or a look at the file as the download begins. The system has the file
  open until it is done. On macOS and Linux that doesn't keep a file or folder on
  a local disk from being deleted; on a network disk it can.
- For that long the file is also locked. **A new download at the same path can
  end with `EngineError::PartialInUse` for a moment after `wait()` has returned**,
  and on a slow disk for longer. Begin it at another path, or try again a little
  later. Where the old file was deleted first, as above, the new download makes
  one of its own and is not held up. Windows has no such lock. A `pause()` gives
  it back before it ends.
- Of what a download does with the disk as it begins, `cancel()` waits only for
  making the partial file. Made later, it could bring back a folder that you have
  deleted.

## Servers that answer oddly

- **The whole file to `If-Range`**, though nothing changed: some caches answer
  every conditional range that way. If the size, ETag and date are still the
  known ones, or there is no ETag in the answer, the ranges are asked for
  without `If-Range` from then on. Every answer is still checked.
- **Another ETag with every reply.** An ETag is believed once two answers have
  agreed on it; from then on another one means another file. If the first range
  answer already differs from the probe, the ETag is dropped when the size and
  `Last-Modified` are the same, or, without a date, when a third answer brings
  a third ETag. The same other ETag twice is a changed file.
  `ResumeState::etag_varies` notes it. A resume then needs the same size and
  date, and without a date it starts over.
- **403 for a connection too many.** While another connection gets data from
  the very same link, that is a cap, and the refused one steps aside. With no
  other at work the link may have expired, or the server may still count a
  connection that was just closed. One connection then repeats the request
  while the others wait: after 0.5, 1 and 2 seconds (`retry_delay`, doubled
  each time) if nothing has come from the link yet or the server has shown a
  cap, and once if the link has delivered. If that doesn't help, the link has
  expired and the source is asked for a fresh one, at most three times. The
  server may still count the last request to the old link, so each fresh one
  gets at least one repeat too, after 0.5, 1 and 2 seconds. A dead link with
  eight connections takes 11 requests and 3.5 seconds. Three fresh links that
  are all dead add two requests each and another 3.5 seconds.
- **No answer to a connection too many**: it is refused, reset or left in
  silence. A bad line does the same by chance, so nothing is decided from it.
  While another connection gets data, the one without an answer leaves its range
  to the others and rests. After half a second (`retry_delay`) one of those that
  rest looks whether there is room. If then more connections are at work than
  before, all come back. If it gets no answer either, the next look is after
  twice the time, up to 16 seconds. When no connection gets an answer, one goes
  on asking and the others rest. 8 MiB from a local server that allows one
  connection and resets the others took 8.8 seconds before this and take 2.6
  now, as long as with a single connection (2.5).
- **403, 429 or 503 to the first request.** The probe is repeated after 0.5, 1
  and 2 seconds as well: four requests in 3.5 seconds, then the error. For a
  403 the engine does that. For 429 and 503 `allmedia-net` does, as
  `NetConfig::retry` says; the figures are those of its default. If the server
  sends a `Retry-After`, that wait counts instead, up to 30 seconds each time.
- **A wait of more than that.** The server is not asked again before it is over,
  by no connection that gets nothing. Those that do get data go on to the end
  and take over the ranges of the others. When none is left, the download ends
  with `EngineError::RateLimited`, which says how long the rest of the wait is,
  and what it has is kept. So a server that asks for an hour gets one request
  per connection.
- **429 or 503 to everybody, without a wait.** One connection asks for all of
  them. After three rounds of four requests without a single new byte the
  download ends: 40 requests at the most with eight connections.
- **A link that expires while old connections go on** looks like a cap at
  first, and refused connections step aside. With the fresh link the cap is
  forgotten and the full number of connections starts again. A server that
  really has one says so again.

Known limits:

- Two downloads from one server that caps connections with 403 don't know of
  each other's connections. The one that gets no connection takes its link for
  expired after the repeats, and fails if there is no fresh one. The same goes
  for a cap that other programs use up. 429 and 503 leave no such doubt.
- Where every reply has another ETag and there is no date, a file that is
  replaced by one of the same size in mid-download can't be noticed.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
