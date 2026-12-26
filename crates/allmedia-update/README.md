# allmedia-update

Finds a new version of an app, downloads the file for this system and checks
it. It reads a signed manifest, compares versions, fetches over `https`, checks
size and SHA-256, and leaves the file ready in a folder.

It puts nothing in place and starts nothing. What is left to do for each system
is [below](#putting-it-in-place). It has no task or timer: the caller decides
when to look. And it holds no key and no address. Without either it is off,
makes no request and says so.

```rust,no_run
use allmedia_net::{Net, NetConfig};
use allmedia_update::{Check, Config, Updates};

# async fn f() -> Result<(), Box<dyn std::error::Error>> {
let net = Net::new(&NetConfig::default())?;
let mut config = Config::new(net, "/path/to/updates", env!("CARGO_PKG_VERSION").parse()?);
config.sources = vec!["https://files.example/update.signed".parse()?];
config.keys = vec!["d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".parse()?];
let updates = Updates::new(config);

match updates.check().await? {
    Check::Available(release) => {
        println!("{} is out: {}", release.version(), release.news().notes);
        let size = release.size();
        let progress = |bytes| println!("{bytes} of {size} bytes");
        let stop = std::future::pending(); // or a future that ends on "Cancel"
        updates.download(&release, progress, stop).await?;
    }
    Check::TooOld(news) | Check::NotForThisSystem(news) => {
        println!("{} is out, to install by hand: {}", news.version, news.notes);
    }
    Check::UpToDate | Check::Off => {}
}

// Right before it is put in place, perhaps after a restart.
if let Some(ready) = updates.ready().await? {
    println!("{} is at {}", ready.version, ready.path.display());
}
// After the start of the new version.
updates.clean().await?;
# Ok(())
# }
```

## The manifest

JSON in an envelope of [`allmedia-signed`](../allmedia-signed/README.md), of the
kind `update`. `apps/allmedia-sign` makes one from the files of a release and
signs it.

```json
{
  "version": "0.2.0",
  "date": "2026-12-25",
  "notes": "https://files.example/0.2.0.html",
  "direct_from": "0.1.0",
  "files": {
    "macos-aarch64": {
      "url": "https://files.example/0.2.0/app.dmg",
      "size": 31457280,
      "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    }
  }
}
```

- `version`: as semver.org has it, `1.2.3` or `1.2.3-beta.1`. It is offered to
  every older version, a `-beta` one too: use another manifest, at another
  address, for testers.
- `date`: a day. `notes`: a page for people, `https` only.
- `direct_from`, optional: the oldest version that can go to this one directly.
  Older ones are told that there is a new version, and to install it by hand.
- `files`: by system: `macos-aarch64`, `macos-x86_64`, `windows-x86_64`,
  `linux-x86_64`, `linux-aarch64`. Leave out what there is no file for.

**What is strict.** Everything above has to be there and right, for every system
in the list and not only the one that asks. A name that comes twice, `null`, a
login in an address, an address of more than 2048 bytes, a file of more than
4 GiB or a signed file of more than 256 KiB makes the manifest unusable.

**What is ignored.** A field with an unknown name, at the top or in the entry of
a file, and an entry for an unknown system, whatever is in it. So a later
manifest can say more, and the versions that are out there still find their
update. It follows that a new field can never be a condition: old versions
would not know that they have to check it. A condition needs a manifest that
they refuse or a file they are not given. `allmedia-sign` does not sign unknown
names, because there they are misspelled ones.

## What is checked

A release is offered only if all of this holds.

1. The manifest came over `https`, is no longer than a signed file can be and
   arrived within `Config::timeout`, 60 seconds unless set.
2. It is signed as an update by one of the keys.
3. Its serial number is not lower than the highest one seen. The number of a
   genuine manifest counts from the moment its signature was found right, also
   if this version can't read the rest.
4. Its version is higher than the one that runs.

A file is ready only if it has the size and the SHA-256 of that manifest.
`ready` reads all of it and checks again each time, against the signed manifest
in the folder. What it returns holds no lock: while a banner with "Restart to
update" stands for hours, other calls and other processes go on, and `clean`
deletes the file once a newer manifest no longer offers it. So call `ready`
again right before the file is used. It gives out only what the newest manifest seen offers. To take back
a release, publish a manifest with a higher number and an older version, or with
the repaired one.

Loopback addresses (`127.0.0.1`, `[::1]`) may use `http`, for tests, but only if
the source of the manifest itself is one.

Limits of this:

- Whoever controls the network can keep a new manifest away. The app then stays
  as it is.
- Redirects are followed by the HTTP client, and only the last link is checked.
  A detour over `http` that ends at `https` is not noticed. Signature and hash
  decide in any case.
- A manifest with the serial number of the last one is accepted, so that a slip
  can be corrected. Give every one a number of its own.
- Whoever can write to the folder can exchange the file between the check and
  its use. Take a folder that only the user can write to.

## Downloads

- A part that arrived stays: after a lost connection, a cancel, a full disk or
  the end of the app. The next `download` goes on from there if the server can,
  and starts anew if not. It does not try again by itself in the middle of a
  file.
- A file that goes on beyond its size is read no further and deleted, and so is
  one with the wrong hash. If the server announces another size, such as that of
  a login page, nothing is read and the part stays.
- A reply that ends too early and never said how long it is: if it went on with
  the part, all that arrived stays. If it was sent from the start, it is thrown
  away, as it may be such a page. A part that was there before is lost then too,
  because the page took its place.
- One download goes on at a time in a folder, also with two processes. The other
  one gets `Error::Busy`, and so does `clean` meanwhile. `ready` never does.
- If a newer manifest arrives during the download, that one decides. If it still
  offers the same file, all is well. If not, the file is deleted and the error is
  `Error::Replaced`: call `check` again.

## The folder

It is for this crate alone.

- `manifest.signed`: the newest manifest, as it came.
- `seen.json`: the highest serial number seen with each key. If it is lost, the
  one in the manifest still counts. When a key is taken out of the app, its
  numbers no longer count, so a stolen key can't block the one that replaces it.
- `update-<version>-<start of its SHA-256>.<ending>`: a file that was whole when
  it was put there. With `.part` at the end: one that is not.
- `manifest.lock`, `download.lock`: empty, for the locks between processes.

`clean` deletes all downloads except what the newest manifest offers.

## Putting it in place

**Not built, and not tried.** This is what a caller has to see to, once there
are packages.

In every case: ask the user, let running downloads come to a stop, call `ready`,
and go on only with what it returns. Check the system's own signature of the new
app as well. It is a second lock with another key.

- **macOS** (`.dmg`): attach the image read-only (`hdiutil attach -nobrowse
  -readonly`), check the bundle in it (`codesign --verify --deep --strict`, and
  that the team is ours), copy it next to the installed one, detach, and swap
  the two by renaming. Then start the new one and quit. If the app is not in a
  place the user can write to, show the image instead.
- **Windows** (`.msi`): check the Authenticode signature, start `msiexec /i` with
  the file, and quit so that the installer can replace the program.
- **Linux, AppImage**: copy the file next to the one that `$APPIMAGE` names, make
  it executable, rename it over the old one and start it.
- **Linux, `.deb` and Flatpak**: nothing. The package manager updates these.
  Leave `Config::sources` empty, so that updates are off.

After the first start of the new version, call `clean`.

## Why it has a version type of its own

`allmedia-patches` has one that reads `0.4.0-beta.1` as `0.4.0`, because a patch
file for `0.4.0` is meant for its test versions too. Here the two have to be told
apart, or nobody would get from the beta to the release.
