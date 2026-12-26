# allmedia-scripts

Site extractors as signed scripts. When a site changes in more than a constant
(those are the business of [`allmedia-patches`](../allmedia-patches/README.md)),
the maintainer can publish a new extractor for it as a piece of JavaScript,
without a release of the app.

A script is one function that is called again and again. It answers with a
request it wants made, or with the media. It runs in the sandbox of
[`allmedia-js`](../allmedia-js/README.md) with nothing of ours in it: no
`fetch`, no timers, no log. The host makes the request, if the signed file
allows it, and calls the function again with the reply.

```rust,no_run
use allmedia_extract::Registry;
use allmedia_net::Net;
use allmedia_scripts::{Config, Limits, ScriptFetcher, Scripts, Version, with_scripts};

# async fn f(net: Net, builtin: Registry) -> Result<(), Box<dyn std::error::Error>> {
let app: Version = env!("CARGO_PKG_VERSION").parse()?;
let mut config = Config::new(net, "/path/to/cache", app);
config.source = Some("https://files.example/scripts.signed".parse()?);
config.keys = vec!["d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".parse()?];
let fetcher = ScriptFetcher::new(config);

// `builtin` is always the registry without scripts.
let registry = || match fetcher.current() {
    Some(file) => with_scripts(&Scripts::from(&*file), app, &builtin, Limits::default()),
    None => builtin.clone(),
};

// At the start, without network.
if let Err(e) = fetcher.load_cached() {
    eprintln!("the cached scripts are not used: {e}");
}
let mut extractors = registry();
// Whenever the caller likes.
match fetcher.refresh().await {
    Ok(_) => extractors = registry(),
    Err(e) => eprintln!("no new scripts: {e}"),
}
# Ok(())
# }
```

A link then goes to the script first. If the script fails, the built-in
extractor gets the link, and the log has a warning with the reason. No key and
no address is built in, and without them nothing is fetched.

`ScriptFetcher` is the fetcher of
[`allmedia-patches`](../allmedia-patches/README.md), whose README says what is
checked and what is in the cache folder. Both can have the same folder. Whoever
gets a file another way opens it with `Scripts::open`, and has to remember the
highest serial number seen.

## The file

JSON in an envelope of [`allmedia-signed`](../allmedia-signed/README.md), of
the kind `scripts`. [`allmedia-sign`](../../apps/allmedia-sign/README.md) makes
one.

```json
{
  "app": {"from": "0.2.0", "before": "0.4.0"},
  "scripts": [
    {
      "id": "tiktok",
      "links": ["tiktok.com"],
      "requests": ["tiktok.com", "api.tiktokv.example"],
      "source": "function step(input) { … }"
    }
  ]
}
```

- `app`, optional: the first version the file is for, and the first that is too
  new for it. One of the two is enough.
- `id`: of the built-in extractor the script stands in for. A script with an id
  the app does not know is left out. `generic`, the id of the fallback, is for a
  site that has no extractor of its own.
- `links`: the hosts whose links the script takes, with their subdomains. A link
  that belongs to the built-in extractor of another site stays there. No script
  can stand in for `streaming`, which reports protected services.
- `requests`: the hosts it may ask, with their subdomains.
- `source`: the script.

The order of the scripts means nothing. If two take the same link, it goes to
the one whose built-in extractor comes first in the app. `generic` is always the
last, so a script for a named site goes before it.

A file replaces the one before it as a whole. `{"scripts": []}` takes everything
back.

Reading is strict. Another field, an id or a host that comes twice, or anything
beyond a limit makes the whole file unusable. The limits: 32 scripts, 32 hosts
in a list, ids of 1 to 64 visible ASCII characters, 128 KiB for one source, and
256 KiB for the file. A host is a domain as links write it: small letters, with
a dot, no port and no `*`. The one exception is `127.0.0.1`, for tests; see
"What a script can reach".

## The contract

The script defines a function `step` at its top level. It is called with

| Field | |
|---|---|
| `v` | The version of this contract: 1 |
| `url` | The link, without a login in it. Always `https`, also if the user's link is `http` (but see `127.0.0.1` below) |
| `state` | What the script gave back with its last request. `null` at first |
| `reply` | The reply to that request. Not there at first |

A reply is `{ status, url, headers, text }`, whatever its status. `url` is where
redirects led. The names of the headers are in small letters; several with one
name are one, with commas.

`step` answers with an object that has exactly one of these:

| Answer | Meaning |
|---|---|
| `{ request: { method, url, headers, body }, state }` | Make this request and call again. `method` is `GET`, unless it is `POST`; only a POST has a `body`, which is a text |
| `{ media: … }` | The item and its formats |
| `{ playlist: … }` | Several items |
| `{ file: … }` | An ordinary file |
| `{ redirect: url }` | What the link stands for is at another one, on this site or another |
| `{ error: { kind, message } }` | There is nothing to get |

Every step runs in a new sandbox: the script is loaded, and `step` is called
once. A global variable is gone at the next step, so what is needed later
belongs in `state`. It can be any plain value: no functions, no cycles.

This one reads a made-up site in three steps. A test runs it as it stands here:

```js
// The page has a key in it, the API gives the streams for it.
function step(input) {
  var site = input.url.split('/').slice(0, 3).join('/');
  var reply = input.reply;

  if (!reply) {
    return { request: { url: input.url }, state: { at: 'page' } };
  }
  if (reply.status === 404) {
    return { error: { kind: 'not_found' } };
  }
  if (reply.status !== 200) {
    return { error: { kind: 'changed', message: 'status ' + reply.status } };
  }

  if (input.state.at === 'page') {
    var found = /data-video="(\d+)" data-key="(\w+)"/.exec(reply.text);
    if (!found) {
      return { error: { kind: 'changed', message: 'no player on the page' } };
    }
    return {
      request: {
        method: 'POST',
        url: site + '/api/streams',
        headers: { 'Content-Type': 'application/json', 'X-Key': found[2] },
        body: JSON.stringify({ video: found[1] })
      },
      state: { at: 'api', id: found[1] }
    };
  }

  var video = JSON.parse(reply.text);
  if (video.protected) {
    return { error: { kind: 'drm' } };
  }
  return {
    media: {
      id: input.state.id,
      title: video.title,
      uploader: { name: video.by },
      duration_ms: video.seconds * 1000,
      formats: video.streams.map(function (stream) {
        return {
          id: stream.height + 'p', kind: 'muxed', ext: 'mp4', url: stream.src,
          width: stream.width, height: stream.height, tbr_kbps: stream.kbps
        };
      })
    }
  };
}
```

### Results

The fields have the names of `allmedia-types`. Those marked with * have to be
there; `null` and `undefined` are the same as leaving a field out. A field with
another name is a mistake.

- **`media`**: `id`*, `formats`*, `title` (the id, if there is none),
  `webpage_url` (the link, if there is none), `uploader` (`name`*, `id`, `url`),
  `description`, `timestamp` (seconds since 1970), `duration_ms`, `thumbnails`
  (`url`*, `width`, `height`), `subtitles` (`lang`*, `url`*, `ext`*,
  `auto_generated`), `http_headers`, `is_live`, `drm`.
- **A format**: `id`*, `kind`* (`muxed`, `video_only`, `audio_only`), `url`*,
  `ext`*, `protocol` (`http`, or `hls`, `dash`), `track`, `vcodec`, `acodec`,
  `width`, `height`, `fps`, `tbr_kbps`, `filesize`, `language`, `note`,
  `http_headers`. No two have the same `id`, and it stays the same when the link
  is read again.
- **`playlist`**: `id`*, `entries`* (each `{ url }` or `{ media }`), `title`,
  `webpage_url`.
- **`file`**: `name`*, `url`*, `size`, `webpage_url`, `http_headers`.

Every value is checked. Links are `http` or `https`. Numbers are whole, except
`fps`, and in the range of what they stand for, so `NaN` is refused; round a
bitrate. Titles and names are cut to 500 characters, descriptions to 10,000,
codecs and notes to 64. Ids and languages are never cut: one that is too long
(256 bytes, 64 for a language) is refused.

A `redirect` has to lead to another page. To the link that was given, with
another `#` part or not, and over `http` or `https`, it is a mistake: a script for short links that answers
with `reply.url` makes it on the day the site stops redirecting. Then the
built-in extractor is tried. The host can't see a longer way in circles in one
answer. Two links that lead to each other, or a new link each time, end after
six links at most, with an error and without the built-in extractor.

### Errors

| `kind` | What the user is told |
|---|---|
| `not_found` | Private, deleted or not there |
| `private` | It requires signing in |
| `drm` | It is DRM-protected and can't be downloaded |
| `geo` | It isn't available in this country |
| `rate_limited` | The site is limiting requests |
| `unsupported` | The link isn't supported |
| `changed` | Nothing yet: the built-in extractor is tried |

The `message`, cut to 200 characters, is for the log. Protected media is
reported and never worked around: use `drm`. A `media` with `drm: true` is
reported in the same way. In a playlist it stays in its place with that mark,
needs no `formats`, and is never downloaded, while the other items can be. Only
if all items have the mark is the whole list reported as protected.

## What a script can reach

- **Only the hosts in `requests`, over `https`.** Any other link is refused
  before anything is sent. So a script gets an `http` link as `https`, with the
  port it has, and can ask for `input.url` as it is. `127.0.0.1` over `http` is for tests, and works only
  if the link the user gave is on `127.0.0.1` itself.
- **Redirects** are followed by the HTTP client, which tells where they ended.
  If that is not a listed host, the script does not get the reply. That a
  listed host sent the request on to another one can't be prevented here, nor
  can a detour be seen that ends at a listed host.
- **No credentials.** The headers that came with the user's link, such as
  `Cookie`, are put on requests to that link's origin by `ExtractCx`. The script
  is not told. Those of an `http` link are for `http`, so they are not on the
  requests of a script, which are `https`. It gets no reply header whose name speaks of a cookie, of
  authorization or authentication, and no login of a link. What a site writes
  into the text of its own page, the script can read.
- A script can set headers, also `Authorization`, as sites have public keys for
  their own web app. It can't set `Cookie`, which would take the place of the
  user's, nor what belongs to one connection or to a part of a file (`Host`,
  `Content-Length`, `Range` and the like).

## What a script can use

All of it is in `Limits`, with these defaults:

| | |
|---|---|
| Steps for one link | 12, so 11 requests at most |
| One request: link, headers and body | 64 KiB |
| The body of one reply | 4 MiB. A longer one is refused, not cut |
| `state` | 256 KiB |
| One answer | 2 MiB |
| Memory of the sandbox | 64 MiB |
| Loading the script, and one call of `step` | 2 s each |
| All of it for one link, with the requests | 60 s |
| Threads of scripts that were given up on | 2; then none is started |

The sandbox runs on a blocking thread, so a slow script holds up no other work.
What that sandbox does not promise is in the README of `allmedia-js` under
"Where the guarantees end": a script written for it can end the process. That is
why only scripts signed by the maintainer are run.

## When the built-in extractor is tried

After the error `changed`, and after everything that is the script's own fault:
an exception, a limit, an answer the contract does not have, a request to a host
that is not listed. Also when another host than that of the link gives no reply:
a listed API can be mistyped or gone while the site still works. And when the
user's link is `http` and its host gives no reply over `https`: the built-in
extractor gets the link as the user gave it.

Otherwise, if the host of the link itself can't be reached, that is the answer,
and so is every other error of the script. `ScriptedExtractor::run` runs a
script without the built-in extractor behind it and tells which of these it was.
