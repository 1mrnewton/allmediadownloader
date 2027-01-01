# allmedia-net

A small async HTTP layer for download tools, built on `reqwest` + `rustls` (ring).

- **Per-host connection limits** shared across your whole app. A permit is held
  until the response body is finished, not just until headers arrive. The number
  can be changed at any time (`HostLimiter::set_max_per_host`).
- **Retries** for timeouts, connection errors, 408/429/5xx with exponential
  backoff, honouring `Retry-After`. A `POST` is never carried out twice.
- **Cookies set on a redirect** go back at the next link on the same origin, by
  their path, and to no other origin. They are never written down.
- **Streaming bodies** chunk by chunk, so large files never sit in memory.
- **Pages in any encoding of the web** as readable text, not only UTF-8.
- **File names as they are meant**, in every form that servers write them in.
- **Errors that say what went wrong**: host not found, connection refused, timed
  out, a bad certificate or other TLS failure, too many redirects, a reply cut
  short or not HTTP at all, an invalid header. After a redirect they name the
  link that failed, not the first one.
- **A failing proxy is not blamed on the site.** The message names the proxy, and
  `NetError::proxy_failure()` says whether it can't be reached, wants a login,
  refused the connection or took too long.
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

## Options for one request

`send_with` and `send_any_with` take `SendOptions` as well:

| Option | What it does |
|---|---|
| `for_origin(names)` | These headers are for the origin of the link, and stay behind when a redirect leaves it |
| `each_hop(headers)` | Asks `headers` (a `HopHeaders`) for more headers at every link the request goes to. What it gives for one link goes to no other |
| `keep_cookies(cookies)` | Cookies that a redirect sets are kept in `cookies` (a `HopCookies`) for further requests. Without it they last for the one request |
| `once()` | The request is not repeated: the first failure is returned |
| `no_reconnect()` | A request that gets no answer is not repeated. One that is answered with 429 or 503 is |
| `https_only()` | A link or a redirect that is not `https` is `NetError::NotHttps`, and no request goes there |
| `file()` | The reply's bytes as the server sends them. Without it, one packed with gzip is unpacked |
| `file_part()` | The same, over a connection of its own: HTTP/1.1, because over HTTP/2 all requests to a server share one. A server that has only HTTP/2, or takes no further connection, is asked with that |

`for_origin` is for headers that are known before the request is sent.
`each_hop` is for those that depend on where it goes, such as cookies: a redirect
from A over B back to A asks three times.

```rust
# use allmedia_net::{HopHeaders, Net, NetError, SendOptions, Url, header};
# fn cookies_for(_: &Url) -> Option<header::HeaderValue> { None }
# async fn run(net: Net, url: Url) -> Result<(), NetError> {
let cookies = HopHeaders::new(|url, _already_there| {
    let cookies = cookies_for(url).map(|cookies| (header::COOKIE, cookies));
    header::HeaderMap::from_iter(cookies)
});
let options = SendOptions::new().each_hop(&cookies);
net.send_with(net.get(url).build()?, &options).await?;
# Ok(()) }
```

A repeated request starts again without what was given before, and asks anew. If
two have headers for the same requests, `first.then(&second)` asks both: the
second sees what the first gave, and has the last word.

## `send_once`, for links you don't trust

A link that a web page names can lead to the user's router, also by a redirect
or by a host name that stands for `192.168.1.1`. `send_once` asks before it
connects, and hands a redirect back instead of following it:

```rust
use allmedia_net::is_private;
# use allmedia_net::{Net, NetError, Url};
# async fn run(net: Net, url: Url) -> Result<(), NetError> {
let request = net.get(url).build()?;
let reply = net.send_once(request, |address| !is_private(address)).await?;
if let Some(to) = reply.redirect() {
    // Ask for `to` in the same way, or don't.
    # let _ = to;
}
# Ok(()) }
```

- The rule is asked about every address the host's name stands for, at the moment
  the connection is opened. A name that changes its address after a check gets
  nowhere. If no address is accepted, nothing is sent and the result is
  `NetError::AddressNotAllowed`.
- Through a proxy only an address in the link itself is asked about: the proxy
  looks names up, in its own network.
- Every request opens a connection of its own. One that another request left open
  could lead to an address that the rule refuses. So this is for a few small
  files, not for a download in parts.
- It takes a host slot like the others, and is never retried.

### What is private

`is_private(address)` is true for every address that nobody on the internet
could reach: this machine, private networks, link-local and shared address
space, multicast, broadcast, documentation, and what is reserved. An IPv6 address
that leads to an IPv4 one (mapped, compatible, NAT64, 6to4, Teredo) is judged by
that. `198.18.0.0/15` and `2001:2::/48` do not count, though they are set aside
for measurements: some VPN programs give every public name an address from the
first. The documentation of the function has the whole list.

`is_local_host(host)` judges the host of a link by itself, without looking it up:
private addresses however they are written (`127.1`, `0x7f.0.0.1`, `[::1]`), names
without a dot, and those below `.localhost`, `.local`, `.internal` and
`.home.arpa`. Ask it before a request that goes through a proxy, and about the
link of every redirect.

## Text

`NetResponse::text`, `text_within` and `decode_text` (for a body you read
yourself) find the encoding as browsers do. The first of these that is known
counts:

1. a byte order mark;
2. for JSON, UTF-8, whatever the header says;
3. `charset=` in the `Content-Type`;
4. for HLS playlists and DASH manifests, UTF-8;
5. for HTML and XML, a `<meta>` or `<?xml encoding=…?>` in the first 1024 bytes;
6. UTF-8 if the bytes are that, else windows-1252.

`names_encoding` says whether step 3 finds one.

Reading text never fails for its encoding: bytes that mean nothing in it become
`U+FFFD`. A limit is on the bytes received. The text they make takes at most
three times as many.

## File names

`disposition_names` reads the names in a `Content-Disposition` header, the
better one first:

| The server sends | The name |
|---|---|
| `filename="a; b.zip"` | `a; b.zip` |
| `filename*=UTF-8''%C3%A9.zip`, or another charset | `é.zip` |
| `filename="%C3%A9.zip"`, encoded like a link | `é.zip` |
| `filename="=?UTF-8?B?w6kuemlw?="`, or `?Q?`, encoded like a mail header | `é.zip` |
| the bytes of `é.zip` in UTF-8 or ISO-8859-1 | `é.zip` |
| `filename="100%.zip"`, or any other encoding that can't be read | as it is written |

A name is text from a stranger, not a path: it can be `../../x`. Make it safe
before you save anything under it. `is_attachment` says whether the server wants
the reply saved. `text_of_name` reads the bytes of a name from elsewhere, such as
the end of a link.

## What is retried

| Method | Sent again after |
|---|---|
| `GET`, `HEAD`, `OPTIONS` | 408, 429, 500, 502, 503, 504, timeouts, failed or lost connections |
| any other (`POST`, `PUT`, `DELETE`...) | 429, 503, a connection that could not be made; nothing once a redirect was followed |

- Four tries in all by default, with waits of 0.5 s, 1 s and 2 s between them.
- A proxy that wants another login (407) is not asked again, whatever the method.
  Its other failures are failed connections: the request never reached the site.
- `Retry-After` replaces those waits, in seconds or as a date. A server that asks
  for more than `RetryPolicy::max_delay` (30 s by default) is not asked again:
  the refusal is the answer, and `NetError::retry_after` says how long it wants to
  be left alone.
- `Net::limited` tells whoever shows a download that a server has turned it away,
  and when it is asked again. It says nothing of one that is not asked again, or
  while another request gets what it asked for.
- A request with a streaming body is sent once, because it can't be copied.

## What it promises

Credentials

- `Cookie`, `Authorization`, the others that `is_credential` recognises, those
  named with `SendOptions::for_origin`, and a login in the link go to the link's
  own origin (scheme, host and port) and to no other. A redirect to another
  origin leaves them behind, and a redirect back does not bring them back
  (`NetResponse::left_origin` tells that it happened).
- A login in a link that a server redirects to is not sent. It is part of
  `NetResponse::url`, so the caller can use it.
- The proxy's login goes to the proxy only, with every request it sees.
- No error and no `Debug` output of this crate shows a link's query, fragment or
  login, a reply's headers or the proxy's login. `shown(&url)` prints a link the
  same way, for messages of your own. The fields of an error (`NetError::url`)
  hold the link in full: don't log those.

`Referer`

- The client never makes one up.
- One that you set stays on a redirect within the origin and is left behind on a
  redirect to another, like a credential.
- Other headers of yours go along, unless you name them for the origin.

Redirects

- Up to `NetConfig::max_redirects` are followed, 10 by default, counted over all
  sites. One more is an error.
- 303, and 301 or 302 after a `POST`, turn the request into a `GET` without its
  body (a `HEAD` stays one). 307 and 308 repeat it as it was.
- A redirect to a link that is not `http` or `https` is
  `NetError::BadRedirect`, which holds that link. One without a link that can be
  read is a reply like any other.

This is about requests sent with `send` and its variants. `Net::client` is the
bare client below them: a `Referer` you give it goes along to every site.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
