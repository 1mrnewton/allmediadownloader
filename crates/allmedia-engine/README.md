# allmedia-engine

A multi-connection HTTP download engine ("download accelerator") for tokio apps.

- **Dynamic segmentation**: a file is split across connections, and a connection
  that finishes early takes half of the largest remaining range, so all of them
  stay busy to the end.
- **Resume across restarts**: `ResumeState` is plain serde data. If the file
  changed on the server (size, ETag, Last-Modified), it starts over instead of
  producing a corrupt file.
- **Link refresh**: implement `Source::refresh` and an expired signed URL
  (401/403/410) is replaced mid-download without losing progress.
- **Adapts to connection caps**: when a server answers extra connections with
  429/503, it carries on with fewer instead of failing.
- **Speed limits**: per download and engine-wide, adjustable live.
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
