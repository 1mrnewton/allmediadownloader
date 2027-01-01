# allmedia-sign

The maintainer's tool: makes the keys that sign patch files, update manifests
and extractor scripts, and signs them. Users don't get it. What a patch file
says is described in [`allmedia-patches`](../../crates/allmedia-patches/README.md),
what an update manifest says in
[`allmedia-update`](../../crates/allmedia-update/README.md), what a file of
scripts says in [`allmedia-scripts`](../../crates/allmedia-scripts/README.md), and
the bytes of a signed file in [`allmedia-signed`](../../crates/allmedia-signed/README.md).

```
allmedia-sign keygen --out <KEYFILE>
allmedia-sign public <KEYFILE>
allmedia-sign manifest --version <VERSION> --date <DAY> --notes <URL> --base <URL>
              [--direct-from <VERSION>] [--min-macos <VERSION>]
              --<SYSTEM> <FILE>...
allmedia-sign sign --kind <KIND> --serial <N> --key <KEYFILE> <PAYLOAD> --out <FILE>
              [--strict]
allmedia-sign verify --public <KEY> <FILE>
```

Build it with `cargo build --release -p allmedia-sign`. That makes one file,
`target/release/allmedia-sign`, which is what `allmedia-sign` stands for in the
commands here. It makes no connections, so it also runs on a machine without
network.

It replaces no file, be it a key or a signed one. So before you sign the next
patches, scripts or manifest, put the last signed file aside, and keep it:

```
mv patches.signed patches-2026122501.signed
```

## Once: make the keys

Make two: one for patches and scripts, and one for updates. Two are better than
one, because they are needed at different times and are not worth the same. The
first comes out whenever a site changes, perhaps every week and in a hurry; the
second only for a release. Whoever has the first can change where the app looks
for things. Whoever has the second can offer everybody another program in place
of the app. With two keys, losing the one that is used all the time does not
cost the other. Patches and scripts share one, as they are signed on the same
occasions.

1. On a machine you trust, best one that is offline, with a USB stick or an
   encrypted disk image as the place for each key, and not the same one for
   both:

   ```
   allmedia-sign keygen --out /Volumes/KEYS/allmedia-patches.key
   allmedia-sign keygen --out /Volumes/RELEASE/allmedia-updates.key
   ```

   Each prints its public key (64 hexadecimal digits) and the id of that. The
   file is the secret half, in PKCS#8 and **not encrypted**. Only your user can
   read it (mode 0600). On Windows it gets the permissions of its folder, so
   choose the folder with care.
2. Make a second copy of each and keep it somewhere else. If the first key is
   lost, new patches and scripts need a release of the app with a new key. If the
   key for updates is lost, installed apps can't be told of that release either:
   people have to find it and install it by hand.
3. Never put a key into the repository, a chat, a cloud folder or CI.
4. Put the public half of `allmedia-patches.key` into the app, with the addresses
   where you will publish. It is no secret, and `allmedia-sign public <KEYFILE>`
   prints it again. All of it goes into one constant, `BUILT_IN` in
   `crates/allmedia-core/src/live.rs`:

   ```rust
   const BUILT_IN: Option<BuiltIn> = Some(BuiltIn {
       keys: &["<the 64 digits after `public key:`>"],
       patches: Some("https://<address>/patches.signed"),
       scripts: Some("https://<address>/scripts.signed"),
   });
   ```

   That is all: the window and the command line are switched on already, and from
   their next release on they look there. `cargo test -p allmedia-core built_in`
   fails if the key or an address can't be read, or an address is not `https`.

   Nothing has to be published yet. An address where there is no file (404 or
   410) is no failure, and the app looks again hours later. For a kind of file
   that you never want to publish, write `None` for its address.
5. Put the public half of `allmedia-updates.key` into the desktop app, with the
   address where you will publish `update.signed`. That goes into another
   `BUILT_IN`, in `apps/allmedia-desktop/src/updates/built_in.rs`:

   ```rust
   const BUILT_IN: Option<BuiltIn> = Some(BuiltIn {
       keys: &["<the 64 digits after `public key:`>"],
       manifests: &["https://<address>/update.signed"],
   });
   ```

   That is all here, too. The next release looks there, and until then the app
   says nothing of updates. Only a release build does: one for work on the app
   asks nobody. `cargo test -p allmedia-desktop built_in` fails if the key or the
   address can't be read, or the address is not `https`.

   Never put one key into the place of the other: a key can sign every kind of
   file, so what keeps the two apart is only which one the app trusts for what.

## Each patch: sign and publish

1. Write `patches.json`:

   ```json
   {
     "patches": {
       "x": {"query_id": "2ICDjqPd81tulZcYrtpTuQ"}
     }
   }
   ```

   First the id of the extractor, then the name of the value. All of them are
   listed in `crates/allmedia-extractors/src/names.rs`, and what a value is for
   shows where the extractor reads it: `x.rs` has this one in
   `patches.str(ID, name::query_id, QUERY_ID)`.

   The file replaces the one before it as a whole, so keep the values that are
   still needed.
2. Sign it, with a serial number that is higher than in every file before. The
   date and a counter do well: `2026122501` is the first of 25 December 2026.
   Apps refuse a file with a lower number than one they have seen, for good. So
   take care not to type a digit too many. Each kind of file is counted apart.

   ```
   allmedia-sign sign --kind patches --serial 2026122501 \
       --key /Volumes/KEYS/allmedia-patches.key patches.json --out patches.signed
   ```

   A payload the app could not read is not signed. A name that no extractor
   reads would change nothing, and no app would say so. So the tool warns of it,
   with the name that comes nearest:

   ```
   warning: no extractor reads `x.querry_id`, so it changes nothing. The nearest name is `x.query_id`.
   ```

   The file is signed all the same, as such a value may be for apps of an older
   version. With `--strict` it is not: the tool ends with 1 and writes nothing.
3. Check the file as the app will:

   ```
   allmedia-sign verify --public <public key> patches.signed
   ```
4. Publish `patches.signed` at the address the app asks, over `https`. Its
   content is public.

Apps find it within 7 hours while they run, and sooner when they meet a page
they don't understand. Then their log says `a signed file is in use`, with the
number.

To take a patch back, publish a file without it, under a new, higher number. If
there was no other, that is `{"patches": {}}`. Putting the old file back does
nothing: apps refuse it. Nor does it help to delete the file: apps go on with the
one they have.

## Each script: sign and publish

For a site that changed in more than a constant. How a script is written is in
the README of [`allmedia-scripts`](../../crates/allmedia-scripts/README.md).

1. Write the script as a file of its own, such as `tiktok.js`, and try it
   against the site with `ScriptedExtractor::run`.
2. Put it into `scripts.json`, with the hosts whose links it takes and the hosts
   it may ask. Name no host it does not need. With `jq`:

   ```
   jq -n --rawfile source tiktok.js '{
     app: {before: "0.4.0"},
     scripts: [{
       id: "tiktok",
       links: ["tiktok.com"],
       requests: ["tiktok.com"],
       source: $source
     }]
   }' > scripts.json
   ```

   The file replaces the one before it as a whole, so keep the scripts that are
   still needed. With `before`, the script ends with the version that has the
   repair built in.
3. Sign it, with a serial number higher than in every file of scripts before:

   ```
   allmedia-sign sign --kind scripts --serial 2026122501 \
       --key /Volumes/KEYS/allmedia-patches.key scripts.json --out scripts.signed
   ```

   The tool loads every script in the sandbox first. One that can't be loaded or
   has no function `step` is not signed. It does not call `step`, so it can't
   tell whether a script works.
4. Check it as the app will: `allmedia-sign verify --public <public key>
   scripts.signed`. It names the scripts, and says so if one is only for tests
   because it lists `127.0.0.1`.
5. Publish `scripts.signed` at the address the app asks, over `https`. Its
   content is public.

To take the scripts back, publish `{"scripts": []}` under a new, higher number.
To delete the file is not enough here either.

## Each release: sign and publish the update manifest

1. Build, sign and notarize the packages first. The manifest holds their hashes,
   so not a byte of them may change afterwards. Give them names without spaces:
   some places change those, and the address would be wrong.
2. Put them where they are published, over `https` and all in one place. Don't
   announce anything yet.
3. Print the manifest for exactly these files. Leave out the systems there is
   no file for:

   ```
   allmedia-sign manifest --version 0.2.0 --date 2026-12-25 \
       --notes https://github.com/1mrnewton/allmediadownloader/releases/tag/v0.2.0 \
       --base https://files.example/v0.2.0/ \
       --min-macos 11.0 \
       --macos-aarch64 dist/AllMedia-0.2.0-arm64.dmg \
       --windows-x86_64 dist/AllMedia-0.2.0-x64.msi > update.json
   ```

   The app shows "What’s new" only for a page of the project on GitHub, and
   leaves the button out for any other.

   It fills in size and SHA-256. The address of a file is the base, which ends
   with a slash, plus its name. So two different files with one name, from two
   folders, are refused: only one of them can be there. Add
   `--direct-from 0.1.5` if older versions than that can't go to this one
   directly.

   `--min-macos` is the lowest macOS that the app runs on, `MIN_MACOS` in
   `packaging/macos/package.sh`. A Mac below it is not offered the update.
   Without it every Mac is, and on one that is too old the new app would take the
   place of the one that works, and not start. There is no such option for the
   other systems: the app can't tell their versions.
4. Read `update.json`, then sign it, with a serial number higher than in every
   manifest before:

   ```
   allmedia-sign sign --kind update --serial 2026122501 \
       --key /Volumes/RELEASE/allmedia-updates.key update.json --out update.signed
   ```

   A manifest the app could not use is not signed, nor one with a name that this
   tool does not know.
5. Check it as the app will: `allmedia-sign verify --public <public key>
   update.signed`. It says for which version and systems it is.
6. Download every one of the files from its address and compare its SHA-256 with
   the one in `update.json`.
7. Publish `update.signed` at the address the app asks. From then on it is
   offered to everybody.

To take a release back, publish a manifest of the version before, or of a
repaired one, under a new, higher number. Whoever has installed it already is
not brought back by that.

## If the key is stolen

Make a new one, and ship a release with only the new public key in its place, for
patches and scripts in `keys` of `BUILT_IN`. The serial numbers of the old key
stop counting with it. Installations that are not updated go on trusting the old
key. If it is the key for updates, sign the manifest of that release with the old
key, at once and with a higher number than any seen, as installed apps know no
other.

For a planned change, ship a release with both keys first, and sign with the
new one once most people have it. Go on counting where the old key left off.
