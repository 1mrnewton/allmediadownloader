# allmedia-net

A small async HTTP layer for download tools, built on `reqwest` + `rustls` (ring).

- **Per-host connection limits** shared across your whole app. A permit is held
  until the response body is finished, not just until headers arrive.
- **Retries** for timeouts, connection errors, 408/429/5xx with exponential
  backoff, honouring `Retry-After`.
- **Streaming bodies** chunk by chunk, so large files never sit in memory.
- `NetError::is_link_expired()` flags 401/403/410, so callers can refresh signed URLs.

```rust
use allmedia_net::{Net, NetConfig, Url};

# async fn run() -> Result<(), allmedia_net::NetError> {
let net = Net::new(&NetConfig::default())?;
let mut res = net.send_builder(net.get(Url::parse("https://example.com/big.iso").unwrap())).await?;
while let Some(chunk) = res.chunk().await? {
    // write chunk to disk
    let _ = chunk;
}
# Ok(()) }
```

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
