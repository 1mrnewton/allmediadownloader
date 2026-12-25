# allmedia-net

A small async HTTP layer for download tools, built on `reqwest` + `rustls` (ring).

- **Per-host connection limits** shared across your whole app. A permit is held
  until the response body is finished, not just until headers arrive.
- **Retries** for timeouts, connection errors, 408/429/5xx with exponential
  backoff, honouring `Retry-After`. A `POST` is never carried out twice.
- **Streaming bodies** chunk by chunk, so large files never sit in memory.
- **Errors that say what went wrong**: host not found, connection refused, timed
  out, a bad certificate or other TLS failure, a proxy that refuses, too many
  redirects, a reply cut short, an invalid header. After a redirect they name
  the link that failed, not the first one.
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

## `send` or `send_any`

`send` returns only 2xx replies. Anything else is a `NetError::Status` with the
status and the link, which is what a download wants. The error prints the link
without its query and login, which can hold secrets; `NetError::url` gives it in
full.

`send_any` returns the last reply whatever its status, so you can read its
headers and body. Use it for APIs that explain a refusal in the reply.
`text_within` reads such a body: if it breaks off or stalls you get what came,
and still have the status.

```rust
# use allmedia_net::{Net, NetError, Url};
# use std::time::Duration;
# async fn run(net: Net, url: Url) -> Result<(), NetError> {
let res = net.send_builder_any(net.get(url)).await?;
if !res.status().is_success() {
    let wait = res.retry_after(); // how long the server asks us to wait
    // e.g. {"error":"removed by its owner"}
    let why = res.text_within(Duration::from_secs(5), 64 * 1024).await;
    # let _ = (wait, why);
}
# Ok(()) }
```

Both take one host slot and follow the same retry rules.

## What is retried

| Method | Sent again after |
|---|---|
| `GET`, `HEAD`, `OPTIONS` | 408, 429, 500, 502, 503, 504, timeouts, failed or lost connections |
| any other (`POST`, `PUT`, `DELETE`...) | 429, 503, a connection that could not be made; nothing once a redirect was followed |

- Four tries in all by default, with waits of 0.5 s, 1 s and 2 s between them.
- `Retry-After` replaces those waits, in seconds or as a date. No wait is longer
  than `RetryPolicy::max_delay` (30 s by default).
- A request with a streaming body is sent once, because it can't be copied.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
