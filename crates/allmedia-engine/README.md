# allmedia-engine

A multi-connection HTTP download engine ("download accelerator") for tokio apps.

- **Dynamic segmentation**: a file is split across connections, and a connection
  that finishes early takes half of the largest remaining range, so all of them
  stay busy to the end.
- **Resume across restarts**: `ResumeState` is plain serde data. If the file
  changed on the server (size, ETag, Last-Modified), or the partial file is
  gone or cut short, it starts over instead of producing a corrupt file.
- **Link refresh**: implement `Source::refresh` and an expired signed URL
  (401/403/410) is replaced mid-download without losing progress.
- **One file, start to end**: every range response is checked against the
  size, ETag and date of the first one, and asked for with `If-Range` when the
  probe returned a strong ETag. A file replaced in mid-download, or a fresh
  link that leads to another file, ends with `EngineError::FileChanged` rather
  than a mix of two files. A server that sends no ETag for the same file, on
  resume or after a link refresh, is not mistaken for one.
- **Never replaces a file by accident**: if anything is at the destination when
  the download is complete (a file, a folder, a link, also a broken one), it is
  left alone and the download is saved as `name (1).ext`, `name (2).ext`, and so
  on. `Outcome::Completed` says where. Checking the
  name and taking it is one step for the system, so two programs never both get
  it. `DownloadOptions::replace` turns this off; the old file is then replaced by the complete new one only.
- **One partial file, one download**: `reserve(part_path)` creates the partial
  file while you choose a name, and exactly one of any number of callers, also
  in other processes, gets the path. It stays reserved through pauses, failures
  and restarts. If the partial file is deleted during a download, the error says
  so (`EngineError::is_partial_file_gone`).
- **Retries count failures in a row**: a connection that keeps breaking but
  keeps delivering is retried until the file is complete; `max_retries`
  failures without a new byte end the download.
- **Credentials stay with their host**: `Cookie` and `Authorization` headers
  given for a link are not sent to another host it redirects to. A user name
  and password inside a link (`https://user:password@host/file`) go with
  every request for the file as `Authorization: Basic`, under the same rule,
  and are kept out of addresses, errors and log lines. A login that a
  redirect names is left out of errors and log lines too; it stays in
  `ProbeInfo::url`, which is where the file is fetched from.
- **Safe file names**: `sanitize_filename` gives a name that works on every
  OS, at most 240 bytes, with its extension kept.
- **Adapts to connection caps**: when a server answers extra connections with
  429 or 503, it carries on with fewer instead of failing. A 403 is taken for
  the same while another connection gets data from the very same link. With no
  other at work it is an expired link; if the server has shown that it caps
  connections, or nothing has come from the link yet, the request is first
  repeated up to three times, because a server can still count a connection
  that was just closed.
- **Checks for room on the disk** as soon as the size is known, before the
  partial file is made. `EngineError::DiskFull` holds the bytes needed and the
  bytes free, also when the disk fills up in mid-download. A resume needs room
  only for what is missing. `free_space(path)` tells how much there is.
- **Downloads share a host's connections**: the connections one host allows
  (`NetConfig::max_connections_per_host`) are divided evenly between the
  downloads on it. A download that starts gets a connection at once and its
  even part soon after: the others close connections they hold beyond theirs
  at their next chunk, or within a quarter second when none arrives, and
  those ranges stay open to their remaining connections. When a download
  ends, the others grow back. With more downloads than connections they take
  turns of about two seconds: one that starts then waits until a turn ends,
  and the download that has been without a connection longest goes first. A
  download that cannot resume keeps its connection.
- **Speed limits**: per download and engine-wide, adjustable live. The
  engine-wide limit is divided evenly between the running downloads, whatever
  their number of connections; what one doesn't use goes to the others, and
  together they stay on the limit.
- Pauses within milliseconds, even while connections are still connecting.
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

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
