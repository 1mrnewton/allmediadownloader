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
    Refresh::New(values) => { /* with_patches(values) from now on */ }
    Refresh::NothingNew | Refresh::NotForThisVersion { .. } | Refresh::Off => {}
}
```

There is no default source and no built-in key. Without either, `refresh` makes
no request and returns `Off`, and without a key `load_cached` finds nothing.
There is no task or timer in here either: the caller decides when to refresh.

## What a file says

The payload is JSON in an envelope of
[`allmedia-signed`](../allmedia-signed/README.md), of the kind `patches`.
`apps/allmedia-sign` makes one.

```json
{
  "app": {"from": "0.2.0", "before": "0.4.0"},
  "patches": {
    "instagram": {"doc_id": "8845758582119845"},
    "gitlab": {"api_base": "https://gitlab.com/api/v4"}
  }
}
```

- `patches`: by the id of the extractor, then by the name of the value. The
  names of each extractor are in its site note. A file replaces the one before
  it as a whole; what it leaves out has its default again. `{"patches": {}}`
  takes everything back.
- `app`, optional: the first version the file is for, and the first one that is
  too new for it. One of the two is enough. Other versions of the app keep what
  they have. A test version such as `0.4.0-beta.1` counts as `0.4.0`.

Reading is strict. Another field, a name that comes twice, or a value beyond a
limit makes the whole file unusable. The limits: 256 extractors, 256 values
each, names of 1 to 64 visible ASCII characters, texts of 4096 bytes, lists of
1024 entries, 4 levels of nesting, 256 KiB for the file.

A value of the wrong type is not noticed here: the extractor that asks for a
string and finds a number uses its default.

## What is checked

A file is used only if all of this holds, and a cached one is checked again on
every load.

1. It came over `https`. A redirect to `http` is refused. Loopback addresses
   (`127.0.0.1`, `[::1]`) may use `http`, for tests, if the source itself is one.
2. It is no longer than a signed file can be, and arrived within
   `Config::timeout`, 60 seconds unless set.
3. It is signed as patches by one of the keys.
4. Its serial number is not lower than the highest one seen. So whoever
   controls the network or the repository can't bring back an old file.
5. What it says can be read, and is for this version of the app.

If not, the values in use stay in use, the cached file stays as it is, and the
caller is told why. Nothing here is fatal.

Limits of this:

- Whoever controls the network can keep a newer file away. The app then goes on
  with what it has.
- Redirects are followed by the HTTP client, and only the last link is checked.
  A detour over `http` that ends at `https` is not noticed. The signature
  decides in any case.
- A new file with the serial number of the last one is accepted, so that a
  slip can be corrected. Between those two there is no older one. Give every
  file a number of its own.

## The cache

Two files in the folder of the caller's choice, each written whole or not at
all:

- `patches.signed`: the file as it came.
- `patches.seen.json`: the highest serial number seen with each key, and the ETag of
  the cached file. The next request sends it, so an unchanged file is not sent
  again.

A damaged or exchanged `patches.signed` is ignored, and the next refresh
replaces it. If `patches.seen.json` is lost, the number in the signed file still
counts.

The numbers are kept by key. When a key is taken out of the app, its numbers no
longer count, so a stolen key can't block the files of the one that replaces it.
