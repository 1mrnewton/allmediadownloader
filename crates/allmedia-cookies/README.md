# allmedia-cookies

A small jar for cookies the user hands over: a `cookies.txt` file or the
cookies a browser extension sends go in, the `Cookie` header for a link comes
out. Written from [RFC 6265](https://www.rfc-editor.org/rfc/rfc6265).

- **It opens no browser.** There is no code here that looks for a browser's
  cookie store or a keychain, and there never will be. Cookies come from a file
  the user picked, or from an extension the user asked.
- **One site at a time.** A `cookies.txt` often has the cookies of every site
  somebody uses. `import_for` keeps those of the site the user named and drops
  the rest.
- **Values stay secret.** No `Debug`, no `Display`, no error and no report of a
  refused cookie shows a value. Errors and reports have no text of the input in
  them at all, because in a broken line nobody can tell which part is the value.
  The `Debug` of a cookie, and of a list, does show names, domains and paths, and
  that of a jar the sites in it.
- **Nothing gets out of the header.** A name or value with a line break,
  another control character or a `;` is refused on its way in.
- **Built for files you do not trust**: it never panics, and the size of a file
  and the number and length of cookies are bounded. Only an ordinary file is
  read: a named pipe would have its reader wait for ever.
- No network, no async runtime, no global state. The dependencies are `url`,
  `serde` and `serde_json`.

## From a file to a header

```rust
use std::time::SystemTime;

use allmedia_cookies::{CookieJar, CookieList, Url};

// CookieList::open_cookies_txt(path) reads the file the user picked.
let file = b"# Netscape HTTP Cookie File\n\
    #HttpOnly_.example.com\tTRUE\t/\tTRUE\t0\tsid\tmade-up\n\
    .example.org\tTRUE\t/\tTRUE\t0\tsid\tof-another-site\n\
    this is no cookie\n";
let list = CookieList::from_cookies_txt(file)?;
for refused in list.refused() {
    println!("{refused}"); // line 4: not seven fields with tabs between them
}

let now = SystemTime::now();
let mut jar = CookieJar::new();
// What is imported again takes the place of all that was there of the site.
jar.import(list, "example.com", now)?;

let page = Url::parse("https://www.example.com/watch?v=1")?;
assert_eq!(jar.header_for(&page, now).as_deref(), Some("sid=made-up"));
let other = Url::parse("https://example.org/")?;
assert_eq!(jar.header_for(&other, now), None);
# Ok::<(), Box<dyn std::error::Error>>(())
```

`import` keeps with the cookies what the list was read from, and `sites()` says
it, with the number of a site's cookies, when they were added and when the last
of them ends.

A header is for one request. When the server redirects, ask the jar again for
the new link: the old header may not go there.

## From a browser extension

`CookieList::from_browser_json` takes a JSON list of cookies as
`cookies.getAll()` gives them to an extension in Chrome, Edge and Firefox:

```rust
use allmedia_cookies::CookieList;

let sent = br#"[{
    "name": "sid", "value": "made-up", "domain": ".example.com", "hostOnly": false,
    "path": "/", "secure": true, "httpOnly": true, "sameSite": "lax",
    "session": false, "expirationDate": 1893456000.25, "storeId": "0"
}]"#;
let cookies = CookieList::from_browser_json(sent)?.import_for("example.com")?;
assert_eq!(cookies[0].domain(), "example.com");
# Ok::<(), allmedia_cookies::Error>(())
```

- Every field the browsers always give has to be there, and of the kind they
  give it. Only `expirationDate` may be missing, and it is ignored for a session
  cookie.
- **A cookie that breaks a rule refuses only itself.** It is reported by its
  place in the list, with a reason and without a word of what is in it. Only
  what is no JSON list at all is an error.
- `sameSite` is ignored. It is about requests that one site makes to another,
  and a download is the user's own.
- A cookie with a `partitionKey` was stored while its site was shown inside
  another one. It is refused, unless that other site is its own.
- `storeId` and other fields are ignored.

## How `cookies.txt` is read

One cookie to a line, seven fields with a tab between them: domain, whether
hosts under it get the cookie, path, secure, expiry date in seconds since 1970,
name, value.

- **Read as they are meant**: LF and CRLF line ends, a byte-order mark, blank
  lines, comments, `#HttpOnly_` in front of the domain, `TRUE` and `FALSE` in
  any case.
- **An expiry date** of 0, or none, is a session cookie. A fraction of a second
  is dropped.
- **A cookie is for all hosts of a domain** if the second field says so or the
  domain starts with a dot. Files disagree about which of the two it is.
- **Six fields** are a cookie with an empty value: some editors cut off the tab
  at the end of a line. **An empty path** is `/`.
- **Every other line is refused** and reported by its number, with a reason and
  without a word of what is in it. The rest of the file is read all the same.
  The first 100 are listed, all are counted.

## Which cookies go with a request

The rules of RFC 6265 5.4, with 5.1.3 for the domain and 5.1.4 for the path:

- The host is the cookie's domain, or a name under it if the cookie is not for
  one host alone. An IP address matches only itself.
- The path is the cookie's path, or one under it: `/foo` covers `/foo/bar` and
  not `/foobar`.
- Secure cookies go over `https`. Over `http` they go to this computer only
  (`localhost`, names under it, `127.0.0.0/8` and `::1`), where nobody can
  listen on the way.
- The cookie has not ended. A session cookie never does here, because nobody
  tells us when the browser is closed; it stays until the user removes it.
- Longer paths come first, then older cookies. A cookie that replaces another
  keeps its place.

In one point the jar does what browsers do and not what RFC 6265 says: a cookie
for `example.com` alone and one of the same name and path for all its hosts are
two cookies, and both are sent. The
[draft that replaces the RFC](https://datatracker.ietf.org/doc/draft-ietf-httpbis-rfc6265bis/)
has it that way too.

## Domains nobody owns alone

A cookie for `co.uk` would go to every site in the country, so it is refused.
Browsers know such domains from the
[Public Suffix List](https://publicsuffix.org), which has more than 10 000
entries and changes often. That is too much for this crate. It has a short rule
instead. A domain belongs to many if it is

- a single label: `com`, `uk`, but also `nas` or another name in a home
  network. `localhost` is the exception.
- `ac`, `co`, `com`, `edu`, `gob`, `gouv`, `gov`, `mil`, `net`, `nom`, `org` or
  `sch` under a country's two letters: `co.uk`, `com.gh`.
- `go`, `ne` or `or`, each in the countries that use it that way. `go` under
  `ci`, `cr`, `id`, `jp`, `ke`, `kr`, `th`, `tj`, `tz` and `ug`; `ne` under
  `jp`, `ke`, `kr`, `tz` and `ug`; `or` under `at`, `bi`, `ci`, `cr`, `id`,
  `jp`, `ke`, `kr`, `mu`, `th`, `tz` and `ug`. Checked against the list on
  2026-12-26.

**What it misses**: regions and towns (`tokyo.jp`, `oslo.no`, `k12.ca.us`),
among them the provinces of Italy and the states of the USA (`go.it`, `or.it`,
`ne.us`, `or.us` and all others), less common words (`info.pl`), countries that
are not written in two Latin letters, and services that give each customer a
name (`github.io`, `blogspot.com`, `herokuapp.com`). A cookie for all hosts of one of these would
go to strangers. Browsers refuse such a cookie and have none to hand over, so it
can only come from a file somebody made by hand. The other effect is that
`sites()` lists the names under it as one site, and `remove_site` removes them
together.

**What it refuses without need**: a site that is called, say, `org.de`, in a
country that sells such names like any other.

`import_for` does not depend on the rule for the site that is named: it never
brings the cookies of a neighbour, `a.github.io` for `b.github.io`.

## Saving

`save` writes the jar to a file, `load` reads it. `to_bytes` and `from_bytes`
do the same without a file. The form is JSON with a version number; a jar from a
newer version is an error of its own, so that nobody writes over it by mistake.

- **The values are in the file as they are.** They are not encrypted: the key
  would have to be in the next file. What protects them is that no other user
  can read the file.
- **On Unix** the file has the mode 0600 from the moment it exists, before
  anything is in it.
- **On Windows** a new file has the rights of its folder. In the user's profile
  (`%LOCALAPPDATA%`, for example) that is the user, the system and the
  administrators. Do not save a jar anywhere else.
- **The file is always whole.** The new one is written beside the old one, in
  the same folder, flushed to the disk, and renamed over it. If the program is
  killed in between, the old one is still there, and beside it a file
  `<name>.<process>-<time>.new` with the cookies of the new one. The first
  `save` after ten minutes removes it: until then it may belong to somebody who
  is still writing it. A program that knows it is alone, as most do when they
  start, need not wait: `remove_leftovers` removes it at once.
- **Several can save at once**, threads or programs. All of them succeed, and
  the last one wins: what the others had is gone. Let one of them own the jar.
  (One that is held up for more than ten minutes, because the computer sleeps,
  can fail. The file is whole then, too.)

## Limits

| What | At most |
|---|---|
| A `cookies.txt` or a JSON list | 16 MB |
| Cookies in one of them, and in a jar | 10 000 |
| A name and its value together | 4096 bytes, as in browsers |
| A path | 1024 bytes, as in browsers |
| A domain | 253 bytes, as in the DNS |

A file or list past the first two is refused as a whole. RFC 6265 asks browsers
to keep at least 3000 cookies, and they keep little more.

## Try it

```text
cargo run -p allmedia-cookies --example cookies-for -- cookies.txt https://www.example.com/
```

prints the names of the cookies in the file that would go with a request for
the link, and the lines that were refused. It never prints a value.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
