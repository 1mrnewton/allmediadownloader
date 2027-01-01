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
| `expired_status` | The status of those other paths: 403 (default), 401 or 410 |
| `expired_run_on` | Transfers that were open when `valid_path` changed go on to their end |
| `announced_len` | The size the main file claims to have, in `Content-Range` and in the `Content-Length` of a `200`. Only the real bytes are sent. 0 (default): the real size |
| `ranges` | Off: `Range` is ignored and every answer is a `200` |
| `drops_left`, `drop_after` | The next `drops_left` range responses are cut after `drop_after` bytes. `usize::MAX` cuts every one; `drop_after = 0` sends headers and no body |
| `chunk_delay_ms` | Delay after each 16 KiB written |
| `slow_first_ms` | Extra delay per chunk for a range that starts at byte 0 (one slow connection) |
| `header_delay_ms` | Delay before the headers of any response longer than one byte |
| `max_conns` | Range requests beyond this many transfers in flight are refused. The 1-byte probe is always let in, but takes a place |
| `cap_status` | The status `max_conns` refuses with: 429 (default), or 503 or 403, which servers use for it too |
| `retry_after` | What such a refusal asks for in `Retry-After`, in seconds or as a date. Empty (default) for no such header |

`chunk_delay_ms` throttles each connection on its own: with 20 ms a
connection carries about 0.8 MiB/s, and a file fetched on eight connections
arrives eight times as fast as on one.

### Knobs on `Server`

| Method | Effect |
|---|---|
| `redirect(path, to)` | `path` answers `302` with `Location: to`. `to` is a path on this server or an absolute URL, such as a second server's `url()` |
| `add_file(path, len, etag)` | A second file on its own path, with its own length, ETag and bytes. Not affected by `valid_path`. Returns its content |
| `add_body(path, body, etag)` | The same with the test's own content: a real video, a playlist, a segment |
| `expire(path)` | An added file's link runs out: 403 from now on, and transfers in flight are cut |
| `add_stream(path, len)` | A file of unknown length on its own path: `200` without `Content-Length`, ETag or ranges, ended by closing the connection. Returns its content |
| `require_basic_auth(path, user, password)` | `path` answers `401` unless the request carries `Authorization: Basic` with exactly these credentials. Checked before anything else the path does, a redirect included. Returns the URL without credentials |
| `set_chunk_delay(path, delay)` | Throttles one path on its own, instead of `chunk_delay_ms` |
| `set_header(path, name, value)` | A header more in every answer of `path` with a file in it: a `Content-Type`, a `Content-Encoding` for a packed body |
| `hold(path, after)` | Holds every transfer on `path` after so many bytes, until the test opens the `Gate` it gets. See below |
| `hold_first(path, after)` | The same for transfers that start at the first byte: one connection slower than the others |
| `replace_file(len, etag)` | A new version of the main file on the same path: other length, ETag and bytes. Cuts the transfers in flight. Returns the new content |
| `count_ended(refusals)` | The server allows a single connection and notices late that it is over: after each answer it refuses that many requests with `cap_status`. Counted and not timed, so a test knows how many there are. 0 turns it off |
| `answer_only(requests)` | So many more requests get something. All after that are refused with `cap_status` and `retry_after`, like by a server that counts requests. `None` takes it back |
| `cut_connections()` | Cuts every transfer in flight at its next chunk, so the client reconnects and sees changed knobs |
| `url()`, `url_for(path)` | The main file's URL; any path on this server |

### Doing something in the middle of a download

Not with a delay: on a busy machine the download is over before the test gets
its turn. A gate holds the transfers until the test has done its part.

```rust
let gate = server.hold("/file.bin", 64 * 1024); // each connection stops there
let handle = engine.start(request);
gate.holds(4).await;                            // four connections are held
*server.state.valid_path.lock().unwrap() = "/fresh.bin".into();
gate.open();                                    // they are cut: the link expired
```

`gate.held()` is the number held right now. The bytes sent before may not have
been read by the client yet; if that matters, wait for what the client says.
A gate that is not opened holds its transfers until the test ends.

### What a test can read back (`server.state`)

| Field | Holds |
|---|---|
| `request_log`, `requests_to(path)` | Every request in order: method, path, headers, body. Use `RequestRecord::header(name)` to assert which headers reached this server |
| `range_log` | Every `Range` header received, in order |
| `requests`, `range_requests` | Counters |
| `bytes_served` | Body bytes written |
| `active`, `max_active` | Transfers in flight now, and the most at once |
| `active_on(path)`, `max_active_on(path)`, `bytes_served_on(path)` | The same per path: how many connections a client holds to one file, and what that file was sent. A closed connection leaves the count at the server's next write |
| `rejected` | Requests refused by `max_conns`, `count_ended` or `answer_only`, whatever the status |
| `unauthorized` | Requests refused with 401 by `require_basic_auth` |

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
