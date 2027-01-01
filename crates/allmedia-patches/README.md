# allmedia-patches

Fixes a site without a release of the app. Most of what breaks an extractor is
a constant that changed: a `doc_id`, a client version, an address. The
extractors read these through a `PatchSet`, each with a default. This crate
fetches a signed file with newer values, checks it, keeps it in a cache and
hands out the `PatchSet`.

```rust
let mut config = Config::new(net, cache_folder, env!("CARGO_PKG_VERSION").parse()?);
config.source = Some("https://…/patches.signed".parse()?);
config.keys = vec![PUBLIC_KEY];
let patches = Patches::new(config);

patches.load_cached()?;                  // at the start, without network
match patches.refresh().await? {         // whenever the caller likes
    Refresh::New(file) => { /* with_patches(file.payload().patches().clone()) from now on */ }
    // Nothing new, nothing published, not for this version of the app, or off.
    _ => {}
}
```

There is no default source and no built-in key. Without either, `refresh` makes
no request and returns `Off`, and without a key `load_cached` finds nothing.
There is no task or timer in here either: the caller decides [when to
refresh](#when-to-refresh).

`Patches` is `Fetcher<Payload>`. The fetcher works for every kind of signed file
whose payload implements `Content`: which kind it is, how it is read and for
which versions of the app it is. It has one file in use at a time
(`Fetcher::current`). The scripts of
[`allmedia-scripts`](../allmedia-scripts/README.md) come with it too. What is
said below about checks and the cache holds for each kind.

## What a file says

The payload is JSON in an envelope of
[`allmedia-signed`](../allmedia-signed/README.md), of the kind `patches`.
`apps/allmedia-sign` makes one.

```json
{
  "app": {"from": "0.2.0", "before": "0.4.0"},
  "patches": {
    "x": {"query_id": "2ICDjqPd81tulZcYrtpTuQ"},
    "gitlab": {"api_base": "https://gitlab.com/api/v4"}
  }
}
```

- `patches`: by the id of the extractor, then by the name of the value. All of
  them are listed in `names.rs` of
  [`allmedia-extractors`](../allmedia-extractors/README.md). A name that no
  extractor reads changes nothing, and the app says nothing about it;
  `allmedia-sign` warns of it. A file replaces the one before it as a whole; what
  it leaves out has its default again. `{"patches": {}}` takes everything back.
- `app`, optional: the first version the file is for, and the first one that is
  too new for it. One of the two is enough. Other versions of the app keep what
  they have. A test version such as `0.4.0-beta.1` counts as `0.4.0`.

Reading is strict. Another field, a name that comes twice, also deep within a
value, an `app` that is `null` or has a `null` in it, or a value beyond a limit
makes the whole file unusable. The limits: 256 extractors, 256 values
each, names of 1 to 64 visible ASCII characters, texts of 4096 bytes, lists of
1024 entries, 4 levels of nesting, 256 KiB for the file.

A value of the wrong type is not noticed here: the extractor that asks for a
string and finds a number uses its default.

## What is checked

A file is used only if all of this holds, and a cached one is checked again on
every load.

1. It came over `https`, every step of a redirect included: a step over `http`
   is not taken. Loopback addresses (`127.0.0.1`, `[::1]`) may use `http`, for
   tests, if the source itself is one.
2. It is no longer than a signed file can be, and arrived within
   `Config::timeout`, 60 seconds unless set.
3. It is signed as patches by one of the keys.
4. Its serial number is not lower than the highest one seen. So whoever
   controls the network or the repository can't bring back an old file. The
   number of a genuine file counts from the moment its signature was found
   right, also if this version can't read the rest.
5. What it says can be read, and is for this version of the app.

If not, the values in use stay in use, the cached file stays as it is, and the
caller is told why. Nothing here is fatal. A server that says no and when to
ask again (`Retry-After`) gives `Error::NotNow`; it is the caller who waits.

A server that says that there is no such file (404 or 410) gives
`Refresh::NotPublished`, which is no error: of the kinds of files, there may be
only one. An earlier file in the cache stays in use.

If another process brought a newer file while this one waited for its reply, the
newer one is taken from the cache, provided that this version of the app can use
it. If it is for other versions, or can't be read, the reply is refused as an
old one (`Refusal::OldSerial`), and what is in use stays in use.

Limits of this:

- Whoever controls the network can keep a newer file away. The app then goes on
  with what it has.
- A new file with the serial number of the last one is accepted, so that a
  slip can be corrected. Between those two there is no older one. Give every
  file a number of its own.

## The cache

In the folder of the caller's choice, which several kinds of files can share.
Each file is written whole or not at all, and its name begins with the kind:

- `patches.signed`: the file as it came.
- `patches.seen.json`: the highest serial number seen with each key, and the ETag of
  the cached file. The next request sends it, so an unchanged file is not sent
  again.
- `patches.looked.json`: when the source was last asked, whether that failed, and
  for how long the server wants to be left alone. See below.
- `patches.lock`: empty. Whoever changes one of the others holds a lock on it,
  from reading a note to writing it. So the app and the command-line tool can
  refresh at the same moment, and the higher number stays.

On Unix only their owner can read the files, and the folder if it is made here.
A link in place of the folder is not followed. On Windows they have the rights
of the folder above.

A program that ends while it writes leaves a file that ends in `.new`. Nobody
reads it, and the next one that writes deletes it.

A damaged or exchanged `patches.signed` is ignored, and the next refresh
replaces it. If `patches.seen.json` is lost, the number in the signed file still
counts.

The numbers are kept by key. When a key is taken out of the app, its numbers no
longer count, so a stolen key can't block the files of the one that replaces it.

## When to refresh

That is the caller's business, but every program with the folder has to know
what the others were told, and a command that runs for a second has to know what
the one before it was told. `Fetcher::keep_look` keeps a `Look`: its time, how
many have failed in a row, and the server's `Retry-After`. `Fetcher::last_look`
reads it. `refresh` does neither.

A note counts for the source it is about and for no other. If two programs ask
at the same moment and only one is told to leave the server alone, that is kept,
whoever writes last.
