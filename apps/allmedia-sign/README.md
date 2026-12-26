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
              [--direct-from <VERSION>] --<SYSTEM> <FILE>...
allmedia-sign sign --kind <KIND> --serial <N> --key <KEYFILE> <PAYLOAD> --out <FILE>
allmedia-sign verify --public <KEY> <FILE>
```

Build it with `cargo build --release -p allmedia-sign`. It makes no
connections, so it also runs on a machine without network.

## Once: make the keys

1. On a machine you trust, best one that is offline, with a USB stick or an
   encrypted disk image as the place for the key:

   ```
   allmedia-sign keygen --out /Volumes/KEYS/allmedia-patches.key
   ```

   It prints the public key (64 hexadecimal digits) and its id. The file is the
   secret half, in PKCS#8 and **not encrypted**. Only your user can read it
   (mode 0600). On Windows it gets the permissions of its folder, so choose the
   folder with care.
2. Make a second copy and keep it somewhere else. If the key is lost, new
   patches need a release of the app with a new key.
3. Never put the key into the repository, a chat, a cloud folder or CI. Whoever
   has it can change where the app looks for things.
4. Put the public key into the app, into `Config::keys` of `allmedia-patches`,
   together with the address of the file in `Config::source`. The public key is
   no secret. `allmedia-sign public <KEYFILE>` prints it again.

## Each patch: sign and publish

1. Write `patches.json`:

   ```json
   {
     "patches": {
       "instagram": {"doc_id": "8845758582119845"}
     }
   }
   ```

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

   A payload the app could not read is not signed.
3. Check the file as the app will:

   ```
   allmedia-sign verify --public <public key> patches.signed
   ```
4. Publish `patches.signed` at the address the app asks, over `https`. Its
   content is public.

To take a patch back, publish a file without it, under a new, higher number.
Putting the old file back does nothing: apps refuse it.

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
       --notes https://files.example/0.2.0.html \
       --base https://files.example/v0.2.0/ \
       --macos-aarch64 dist/AllMedia-0.2.0-arm64.dmg \
       --windows-x86_64 dist/AllMedia-0.2.0-x64.msi > update.json
   ```

   It fills in size and SHA-256. The address of a file is the base, which ends
   with a slash, plus its name. Add `--direct-from 0.1.5` if older versions than
   that can't go to this one directly.
4. Read `update.json`, then sign it, with a serial number higher than in every
   manifest before:

   ```
   allmedia-sign sign --kind update --serial 2026122501 \
       --key /Volumes/KEYS/allmedia-updates.key update.json --out update.signed
   ```

   A manifest the app could not use is not signed, nor one with a name that this
   tool does not know.
5. Check it as the app will: `allmedia-sign verify --public <public key>
   update.signed`. It says for which version and systems it is.
6. Download one of the files from its address and compare its SHA-256 with the
   one in `update.json`.
7. Publish `update.signed` at the address the app asks. From then on it is
   offered to everybody.

To take a release back, publish a manifest of the version before, or of a
repaired one, under a new, higher number. Whoever has installed it already is
not brought back by that.

## If the key is stolen

Make a new one, and ship a release with only the new public key in it. The
serial numbers of the old key stop counting with it. Installations that are not
updated go on trusting the old key.

For a planned change, ship a release with both keys first, and sign with the
new one once most people have it. Go on counting where the old key left off.
