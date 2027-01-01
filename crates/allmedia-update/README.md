# allmedia-update

Finds a new version of an app, downloads the file for this system, checks it
and puts it in the place of the app that runs. It reads a signed manifest,
compares versions, fetches over `https`, checks size and SHA-256, and leaves the
file ready in a folder. A call of its own [installs it](#putting-it-in-place).

It does nothing by itself: it has no task or timer, and the caller decides when
to look and when to install. And it holds no key and no address. Without either
it is off, makes no request and says so.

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
    Check::TooOld(news) => {
        println!("{} is out, to install by hand: {}", news.version, news.notes);
    }
    Check::NotForThisSystem(news, why) => {
        println!("{} is out, but not for this system: {why}", news.version);
    }
    Check::UpToDate | Check::Off => {}
}

// When the user says so, perhaps after a restart of the app.
if let Some(ready) = updates.ready().await? {
    println!("{} is at {}", ready.version, ready.path.display());
}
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
      "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
      "min_os": "13.3"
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
- `min_os`, optional, for each file: the lowest version of the system that it
  runs on, one to four numbers. For a Mac that is the `LSMinimumSystemVersion` of
  the app. On an older system the version is not offered, and
  `Check::NotForThisSystem` says why. Only a Mac tells its version in a way that
  needs no other crate, in a file. A file for Windows or Linux with this field
  would be offered to nobody, so `allmedia-sign` does not sign one.

**What is strict.** Everything above has to be there and right, for every system
in the list and not only the one that asks. A name that comes twice, `null`, a
login in an address, an address of more than 2048 bytes, a file of more than
4 GiB or a signed file of more than 256 KiB makes the manifest unusable.

**What is ignored.** A field with an unknown name, at the top or in the entry of
a file, and an entry for an unknown system, whatever is in it. So a later
manifest can say more, and the versions that are out there still find their
update. It follows that a new field can never be a condition: old versions
would not know that they have to check it. A condition needs a manifest that
they refuse or a file they are not given. (`direct_from` and `min_os` are
conditions, and every app that looks for updates knows both: they came before
the first one did.) `allmedia-sign` does not sign unknown names, because there
they are misspelled ones.

## What is checked

A release is offered only if all of this holds.

1. The manifest came over `https`, is no longer than a signed file can be and
   arrived within `Config::timeout`, 60 seconds unless set.
2. It is signed as an update by one of the keys.
3. Its serial number is not lower than the highest one seen. The number of a
   genuine manifest counts from the moment its signature was found right, also
   if this version can't read the rest.
4. Its version is higher than the one that runs, and there is a file that runs
   on this system.

A file is ready only if it has the size and the SHA-256 of that manifest.
`ready` reads all of it and checks again each time, against the signed manifest
in the folder. What it returns holds no lock: while a banner with "Restart to
update" stands for hours, other calls and other processes go on, and `clean`
deletes the file once a newer manifest no longer offers it. So call `ready`
again right before the file is used; `carry_out` reads and checks it once more.
It gives out only what the newest manifest seen offers. To take back a release,
publish a manifest with a higher number and an older version, or with the
repaired one.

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
  its use. The folder is made for the user only; if there is one already, its
  rights stay as they are.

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

- `mount/`: where a disk image is attached while an app is copied out of it.

On Unix the folder and all in it can be read by the user only (0700 and 0600).

`clean` deletes all downloads except what the newest manifest offers.

## Putting it in place

```rust,no_run
use allmedia_update::{Install, Running, Updates, wait_for_old_version};

fn main() {
    // Before anything else, in every version from the first on.
    wait_for_old_version();
    // ...
}

/// "Restart" was clicked. Everything is paused and saved.
async fn restart(updates: &Updates) -> Result<(), Box<dyn std::error::Error>> {
    let running = Running::this(env!("CARGO_PKG_VERSION").parse()?)?;
    // Now, and not before the user was asked.
    let Some(ready) = updates.ready().await? else {
        return Ok(());
    };
    let installed = Install::plan(&ready, &running)?.carry_out().await?;
    installed.start_again(["--after-an-update"])?;
    // Then end this process.
    Ok(())
}

/// The app is up and works.
async fn started(updates: &Updates) -> Result<(), Box<dyn std::error::Error>> {
    let running = Running::this(env!("CARGO_PKG_VERSION").parse()?)?;
    updates.clean_after(&running).await?;
    Ok(())
}
```

`plan` changes nothing. It says what will be replaced, or why nothing can be:

| Refused | When |
|---|---|
| `PackageManager` | the program is where a `.deb`, Flatpak, Snap or Nix puts it. Leave `Config::sources` empty there, so that updates are off |
| `NotInstalled` | it runs from anywhere else, such as cargo's folder |
| `WrongSystem` | the file does not end in `.dmg`, `.AppImage` or `.msi`, as this system needs |
| `NotWritable` | the user can't change the folder the app is in. That includes an app that runs from the image it came in, or that macOS runs from a hidden place because it was never moved after the download |
| `NotOurs` | the app belongs to another user, or `$APPIMAGE` is a link |
| `Gone` | the app was moved, renamed or deleted since it was started. It names the hidden copy beside that place, if that is the version that runs |
| `PlaceTaken` | an install was [cut off](#if-it-is-cut-off), and something else is at the place of the app now. It names the hidden copy |
| `NotNewer` | that version or a later one runs already |

`carry_out` takes a few seconds and reads the file once more. If it fails, the
old app is at its place, whole, and what was begun is removed. On disks that
can't exchange two names there are [two exceptions](#if-it-is-cut-off), with
errors of their own, `NotPutBack` and `PlaceTaken`. An app that is moved away
meanwhile is not followed: that is `Gone` as well. So is an app of somebody else
at its place, which is never replaced. What tells is the identifier in the update.
If it is not that of the app at the place, and the version or the program that
runs is not there either, then the app at the place is the wrong one. Otherwise
the update is, and the error is `OtherApp`.

The text of an `InstallError` is for people and can be shown as it is: what
happened, and what to do. What `codesign`, `hdiutil` or the system said is not in
it. `{:?}` has that, for a log. The text has at most 100 characters, but for those
that name a hidden copy of the app or a file with its whole path: give these room
for about 150.

On a Mac the app at the place need not be the one that runs: somebody can put a
newer one there by hand and not start it yet. Then `carry_out` fails with
`NewerInstalled` and leaves it there; all it takes is a restart of the app. One
with the same number as the update is replaced, because it can be a test version
of it: an app's own list can't say `-beta.1`. An AppImage doesn't tell its version
without being run, and on Windows this is up to the installer.

- **macOS** (`.dmg`): `hdiutil` attaches the image read-only and unseen. There
  has to be one app at its top, with the bundle identifier of the running app
  and the version of the manifest (without its `-beta.1`, which Apple does not
  allow there). `codesign` checks its seal. Its `LSMinimumSystemVersion`, if it
  has one, must not be above the version of this Mac, whatever the manifest said
  in `min_os`: an app that does not start never takes the place of one that does
  (`NeedsOs`, with both versions). One whose list can't be read is refused with
  `UpdateUnreadable`. `ditto` copies it beside the running
  app, the image is detached, and the copy is checked again. Then the two change
  names.
- **Linux, AppImage**: the file is copied beside the one that `$APPIMAGE` names,
  hashed there, made executable and renamed over it. `$APPIMAGE` counts only if
  the program is in `$APPDIR`: a terminal that is an AppImage hands both on to
  all that is started in it.
- **Windows** (`.msi`): `msiexec /i` is started with the file, and the caller
  ends. The installer replaces the programs and does not start the new version,
  so nor does `start_again`. **Not tried on Windows**, only the command line is
  tested. The Authenticode signature is not looked at here.

No shell is involved, and the three programs of macOS are called by their full
paths.

### Who is trusted

The signature of the manifest vouches for the file in every case. On a Mac the
system's own signature comes on top of it:

- If the running app is signed by a team, the new one has to be signed by the
  same one, with a certificate that Apple gave out.
- If it is not, which is so for every build without a certificate, the new one
  needs an unbroken seal, but that can be from anybody. Then only the
  manifest's signature vouches for it.

### If it is cut off

The new app gets its place in one step, so at any moment there is a whole one,
the old or the new. This holds for a crash, and for a power cut too, because
the copy is written to the disk first. `clean_after`, called once after the
start, removes the rest: a copy that was not finished, an image that is still
attached, and the version before. That one stays until then, as
`.<name>.update-old` beside the app. Nothing brings it back by itself.

An app can have folders that may not be changed, and nothing can be deleted out
of those. So the rest gets its user's rights to its own folders first. If it
still can't be deleted, `clean_after` says so each time, and the next install
goes on beside it, with `-2` at the end of the name.

The exception is a disk that can't exchange two names. APFS can, HFS+ and network
drives may not. There it takes two renames. If the second fails, the first is
undone. If the process ends just between them, or if the first can't be undone
either, there is no app at its place, and both versions lie beside it, whole, as
`.<name>.update-old` and `.<name>.update-new`. Nothing deletes them then: they
are all there is of the app. `NotPutBack` says where they are, for the user, who
has to rename one of them.

Between those two renames somebody else can put something at the place. It is
left alone, and the error is `PlaceTaken`. The old version is beside it then, as
`.<name>.update-old`. If this app came there, in whatever version, the old one is
deleted like any other. If it is anything else, such as a file, an empty folder,
a link or an app with another bundle identifier, nothing deletes the old one, and
every later `plan` of that version is refused with `PlaceTaken` until the user
has moved the other thing away and renamed the old one. A hidden copy in another
version than the one that runs is a leftover that could not be deleted. Nobody is
told to rename that one: the answer is `Gone` then.

Something else can also come to the place at the very last moment, after all
checks. So what was moved aside is looked at once more. If it is not this app, or
if it is a version newer than the update, it is put back, the copy is deleted,
and the error is `Gone` or `NewerInstalled`. If the disk does not do even that,
the error is `NotPutBack`, and it names what was moved aside.

One app goes with one folder of updates. Two that share an app and not the
folder do not see each other's locks.

### Starting again

`start_again` starts the new program at once, with `--after-update=<process>` as
its first argument and a pipe to read from. `wait_for_old_version` waits until
that pipe is closed, which the system does when the old process ends, and until
the old process is no longer its parent. By then all its locks are gone. Then it
runs the program anew, without that argument. So `wait_for_old_version` must stay
in every later version: without it the new one finds the old one still running.

## Why it has a version type of its own

`allmedia-patches` has one that reads `0.4.0-beta.1` as `0.4.0`, because a patch
file for `0.4.0` is meant for its test versions too. Here the two have to be told
apart, or nobody would get from the beta to the release.
