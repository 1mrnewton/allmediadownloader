# allmedia-testkit

Local HTTP/1.1 servers for the tests of the other crates. Written by hand on
tokio sockets, so no mock-server dependency. Not published.

Every server binds `127.0.0.1` on a free port and lives until the test's
runtime ends. Each connection serves one request (`Connection: close`).

## The file server: `serve`

```rust
let server = serve(ServerConfig {
    chunk_delay: Duration::from_millis(5),
    ..ServerConfig::new(4 * 1024 * 1024)
})
.await;
let url = server.url(); // http://127.0.0.1:<port>/file.bin
```

It serves one file at `/file.bin` with `Range` support and the ETag `"v1"`.
`server.body` holds its bytes: byte `i` is `(i * 31 + 7) % 251`, so a wrong
offset shows up as wrong content.

`ServerConfig` (start-up): `len`, `ranges`, `chunk_delay` (per 16 KiB written),
`content_disposition`.

### Knobs, changeable while a download runs (`server.state`)

| Knob | Effect |
|---|---|
| `etag` | The `ETag` header, quotes included. Empty: not sent |
| `last_modified` | The `Last-Modified` header. Empty (default): not sent |
| `ignore_if_range` | Answer `206` even when `If-Range` names another version. Default: such a request gets `200` and the whole file |
| `valid_path` | The only path of the main file; other paths get 403 and transfers on the old path are cut (an expired link) |
| `ranges` | Off: `Range` is ignored and every answer is a `200` |
| `drops_left`, `drop_after` | The next `drops_left` range responses are cut after `drop_after` bytes. `usize::MAX` cuts every one; `drop_after = 0` sends headers and no body |
| `chunk_delay_ms` | Delay after each 16 KiB written |
| `slow_first_ms` | Extra delay per chunk for a range that starts at byte 0 (one slow connection) |
| `header_delay_ms` | Delay before the headers of any response longer than one byte |
| `max_conns` | Range requests beyond this many transfers in flight get 429 |

### Knobs on `Server`

| Method | Effect |
|---|---|
| `redirect(path, to)` | `path` answers `302` with `Location: to`. `to` is a path on this server or an absolute URL, such as a second server's `url()` |
| `add_file(path, len, etag)` | A second file on its own path, with its own length, ETag and bytes. Not affected by `valid_path`. Returns its content |
| `replace_file(len, etag)` | A new version of the main file on the same path: other length, ETag and bytes. Cuts the transfers in flight. Returns the new content |
| `cut_connections()` | Cuts every transfer in flight at its next chunk, so the client reconnects and sees changed knobs |
| `url()`, `url_for(path)` | The main file's URL; any path on this server |

### What a test can read back (`server.state`)

| Field | Holds |
|---|---|
| `request_log`, `requests_to(path)` | Every request in order: method, path, headers, body. Use `RequestRecord::header(name)` to assert which headers reached this server |
| `range_log` | Every `Range` header received, in order |
| `requests`, `range_requests` | Counters |
| `bytes_served` | Body bytes written |
| `active`, `max_active` | Transfers in flight now, and the most at once |
| `rejected` | Requests refused with 429 by `max_conns` |

Two servers give two hosts (same address, different ports), which is how
cross-host behaviour is tested:

```rust
let first = serve(ServerConfig::new(100)).await;
let second = serve(ServerConfig::new(1 << 20)).await;
let link = first.redirect("/start", second.url().as_str());
// ... download `link` with a Cookie header ...
assert!(second.state.request_log.lock().unwrap().iter().all(|r| r.header("cookie").is_none()));
```

## The pages server: `serve_pages`

For code that reads pages and APIs, such as extractors.

```rust
let base = serve_pages(vec![
    Page::new("/watch?v=1", "text/html", "<html>...</html>"),
    Page::new("/api/item", "application/json", r#"{"error":"gone"}"#).with_status(404),
    Page::new("/api/busy", "text/plain", "").with_status(429).with_header("Retry-After", "2"),
    Page::redirect("/short", "/watch?v=1"),
])
.await;
```

- A page is matched by its exact path, query string included, whatever the
  method. Anything else is a 404 with an empty body.
- `Page::new` answers 200. `with_status` changes the status, `with_header` adds
  a response header (call it again for several, also with the same name), and
  `Page::redirect(path, location)` is a 302.
- `serve_pages_logged` returns a `PageServer` with the base URL and a
  `request_log` (`requests_to(path)`), with the same `RequestRecord` as the
  file server.
