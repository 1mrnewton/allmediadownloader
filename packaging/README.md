# Packaging

What turns a release build into something people can install. macOS is built;
Windows and Linux have a list of what they will need.

| File | What it is |
|---|---|
| `macos/package.sh` | Makes the app bundle and the disk image |
| `macos/test.sh` | Tests that `package.sh` stops where it can't work and lets go of its image, with two small programs in the place of the app |
| `macos/Info.plist` | What macOS reads about the app |
| `macos/opens/` | Links and files the app may offer to open, each a part of its own, none in use yet |
| `macos/icon/` | The icon: two drawings, the PNGs and the `.icns` made from them |
| `licences.py` | Writes the licences of everything in the shipped programs |
| `test_licences.py` | Its tests: `python3 packaging/test_licences.py` |

## macOS

```sh
packaging/macos/package.sh              # for the kind of Mac it runs on
packaging/macos/package.sh universal    # for Apple silicon and Intel in one
```

It needs Rust, Xcode with its Metal compiler (gpui compiles its shaders; the
command line tools alone don't have it), and what macOS brings. It says what is missing before it builds anything. Nothing
is installed, and all of it goes to `target/package/<version>-<arch>`:

| Result | `arm64` | `universal` |
|---|---|---|
| `All Media Downloader.app` | 17 MB | 34 MB |
| `AllMediaDownloader-<version>-<arch>.dmg`, with the app and a link to Applications | 5.7 MB | 13 MB |
| `allmedia.dSYM`, `allmedia-native-host.dSYM` | 105 MB | 204 MB |

(December 2026. The Intel half was built and checked, and not started.)

A second run gives the same app, byte for byte and with the same dates, and so
does a build from nothing on the same machine. The file of the image differs
each time, though what is in it does not.

### In the bundle

```text
Contents/Info.plist
Contents/MacOS/allmedia                the app
Contents/MacOS/allmedia-native-host    started by the browser, finds the app beside it
Contents/Resources/AllMedia.icns
Contents/Resources/Licences.txt
```

- **`amd` is not in it.** Nothing in the app offers the command line tool, and
  in a bundle nobody would find it. It gets a download of its own.
- **The identifier** is `APP_ID` in `apps/allmedia-desktop/src/main.rs`; the
  script reads it there. macOS ties permissions to it, so it must not change
  after the first release.
- **macOS 11.0 or later.** That is Rust's floor on Apple silicon
  ([platform support](https://doc.rust-lang.org/rustc/platform-support/apple-darwin.html);
  on Intel it is 10.12), and gpui 0.2.2 compiles its shaders for 10.15.7 (its
  `build.rs`). The script builds for 11.0 and checks that both programs say so.
  They were not tried on a system older than 27.0.
- **It claims no links and no files.** The app can't take them from the system
  yet. When it can, the name of the part goes into `OPENS` in `package.sh`.
- **`LSMultipleInstancesProhibited` is not set.** The app finds a running one
  by itself and hands its links over.

### The icon

`icon/icon.svg` is the mark of DESIGN 6.5 on macOS's rounded square: 824 of
1024 wide, and the mark 62 % of that, so that one unit of its grid is 32. From
32 px up every edge of the mark falls on a whole pixel. At 16 px a unit is half a pixel,
so `icon-16.svg` has the parts moved to whole ones. After a change to either,
`icon/make.sh` makes the rest again.

### Licences

`licences.py` asks `cargo tree` which crates are in the programs, and writes
one text file with their names, licences, links and texts. It stops, and names
every crate that is in the way, when one

- names no licence;
- is under a licence that is not in `KNOWN`, the list in the script. Where a
  crate leaves the choice, one choice that lies wholly in `KNOWN` is enough:
  `Apache-2.0 OR GPL-2.0-only` is Apache-2.0 for us, and the file says so;
- brings licence files, and they are not the texts of what it names: all of
  them for an `AND`, one of them for an `OR`. A notice is added, and does not
  count as a text;
- brings no text at all. The usual one is filled in for MIT, Apache-2.0 and
  CC0, which many crates name and forget.

Then somebody reads what the crate brings, and adds the licence to `KNOWN` or
the crate, with its version, to `READ`. In December 2026 `READ` is empty.

### Reading a crash report

The programs are stripped, and the numbers in a crash report mean nothing
without the `.dSYM` of the same build. **Keep it for every release**, beside
the image. `crates/allmedia-log/README.md` says how to read a report with it.

Paths of the machine that built it are replaced (`/cargo`, `/allmedia`,
`/rust`). One stays: gpui's compiled shaders say where they were made. A
release made in an account whose name nobody should know belongs on another
machine.

### Trying it

By its path, with folders to throw away:

```sh
run=$PWD/target/package/run
mkdir -p "$run"
ALLMEDIA_DATA_DIR=$run/data ALLMEDIA_DOWNLOAD_DIR=$run/downloads \
    target/package/<version>-<arch>/"All Media Downloader.app"/Contents/MacOS/allmedia
```

Two things are left outside of that folder even so:

- AppKit writes a small file to `~/Library/Preferences`. Under `sandbox-exec`
  with a profile that has `(deny file-write*)` for all but that folder, and
  `(deny user-preference-write)`, the app starts and leaves no file.
- macOS puts the app on its list of what can open things. Making the bundle
  does not do that, only starting it. This takes it off again:

  ```sh
  /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -u <the app>
  ```

### Signing and notarization

**Not tried.** It needs the owner's Apple Developer account. Without it the
signature is ad-hoc: good on the Mac that made it, refused by Gatekeeper on
any other. The hardened runtime is on in both cases, and the app starts and
works with it, without an entitlement.

1. The *Developer ID Application* certificate is in the keychain. Its name
   goes into `SIGN_IDENTITY`, at the top of `package.sh` or outside:

   ```sh
   SIGN_IDENTITY="Developer ID Application: … (TEAMID)" packaging/macos/package.sh universal
   ```

   That signs the native host, the app and the image, with the hardened
   runtime and a timestamp.
2. Once for each machine, the login for Apple's service, from an App Store
   Connect API key:

   ```sh
   xcrun notarytool store-credentials allmedia --key AuthKey_….p8 --key-id … --issuer …
   ```

3. Have the image checked, and fasten the answer to it:

   ```sh
   xcrun notarytool submit AllMediaDownloader-….dmg --keychain-profile allmedia --wait
   xcrun stapler staple AllMediaDownloader-….dmg
   ```

   If it is refused, `xcrun notarytool log <id> --keychain-profile allmedia`
   says why.
4. Check it as another Mac would:

   ```sh
   xcrun stapler validate AllMediaDownloader-….dmg
   spctl --assess --type open --context context:primary-signature -v AllMediaDownloader-….dmg
   ```

`stapler` changes the image. A checksum for the self-update is made after it.

## Windows

Nothing is built. It will need:

- an installer for one user, without administrator rights, that puts
  `allmedia.exe` and `allmedia-native-host.exe` in one folder: the host looks
  for the app beside itself;
- a registry key for each browser with the path of the native host's manifest
  (`allmedia-native-host manifest` writes the text and names the key), and an
  uninstaller that takes them out again;
- `magnet:`, `.torrent` and `amd://` in the registry, when the app takes them;
- an `.ico` from the mark on a full square, radius 8 at 256 px (DESIGN 6.5),
  built into the program with the version;
- the `.pdb` of each release, kept as the `.dSYM` is here;
- `licences.py --target x86_64-pc-windows-msvc`;
- a signature on both programs and on the installer (SignPath).

## Linux

Nothing is built. It will need:

- an AppImage and a `.deb`, with `allmedia` and `allmedia-native-host` in one
  folder;
- a `.desktop` file named after `APP_ID`, because Wayland finds the icon of a
  window by that name, with `x-scheme-handler/magnet` and
  `application/x-bittorrent` when the app takes them;
- **another `APP_ID` before that.** A part of a D-Bus name must not begin with
  a digit, and `1mrnewton` does; the
  [specification](https://dbus.freedesktop.org/doc/dbus-specification.html)
  writes `_1mrnewton`. Flatpak uses the same names. macOS allows no `_`, so
  one name for all needs another domain;
- the icon as PNGs from the mark on a full square, and the SVG;
- the native host's manifests in each browser's folder;
- a build on an old enough distribution, since glibc only works upwards;
- the debug file of each release, and `licences.py --target
  x86_64-unknown-linux-gnu`.
