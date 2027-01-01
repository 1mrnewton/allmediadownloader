# Packaging

What turns a release build into something people can install. macOS is built
and tried. The packages for Linux are made with stand-ins for the programs, and
not tried there yet. The installer for Windows is written and checked as text,
and not built yet.

| File | What it is |
|---|---|
| `macos/package.sh` | Makes the app bundle and the disk image |
| `macos/test.sh` | Tests that `package.sh` stops where it can't work and lets go of its image, with two small programs in the place of the app |
| `macos/Info.plist` | What macOS reads about the app |
| `macos/app.entitlements` | What the app may do under the hardened runtime: ask another app for something |
| `macos/opens/` | The links and files the app is offered for, each a part of its own |
| `macos/icon/` | The icon: two drawings, the PNGs and the `.icns` made from them |
| `linux/package.sh` | Makes the `.deb` and the AppImage from programs that were built on Linux |
| `linux/test.py` | Tests all of `linux/` with stand-ins for the programs, on any system |
| `linux/stand_in.py` | Writes those stand-ins |
| `linux/programs.py` | Reads from the programs which libraries they need |
| `linux/deb.py` | Puts a folder into a `.deb` |
| `linux/app.desktop`, `linux/AppRun`, `linux/firefox.json` | The app in the menu, the start of the AppImage, and the native host's manifest for Firefox |
| `linux/icon/` | The icon: a drawing, five more for small sizes, and the PNGs made from them |
| `windows/` | The installer for Windows. [Its README](windows/README.md) has a list of its own |
| `check-systems.sh` | Checks the code for Windows and Linux on another system |
| `extension.py` | Puts the browser extension into each of the packages, and with `--zip` into the archives that are [handed in for signing](../extensions/browser/README.md#for-the-maintainer-signing) |
| `test_extension.py` | Its tests: `python3 packaging/test_extension.py` |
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
Contents/Resources/browser-extension/  the extension, see below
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
- **It can open magnet links, `.torrent` files and its own links**, see
  [below](#links-and-files). `OPENS` in `package.sh` has the names of the parts
  of `macos/opens/`; `OPENS= packaging/macos/package.sh` makes a bundle without
  them.
- **`LSMultipleInstancesProhibited` is not set.** The app finds a running one
  by itself and hands over what is on its command line. **The limit:** macOS
  gives a link or a file to an app as an event and not on the command line. If
  it starts a second process for one, that process ends before the event
  reaches it. The link is lost, and the running app only shows its window. This
  happens with a second copy of the bundle, or with `open -n`. With one copy
  macOS gives the event to the app that runs. That follows from the code, and
  was not tried on a Mac.

### Links and files

All three systems get the same: `magnet:` links, `.torrent` files, and links
that begin with `allmedia:`.

**A package offers the app, and never makes it the one that opens them.** What
opens a magnet link or a torrent now goes on doing so until the user chooses
another. On macOS the app is an `Alternate` for `.torrent` files, on Linux it
is in the `MimeType` of its `.desktop` file, and no script calls `xdg-mime`. On
Windows it is on the lists that Windows chooses from. If nothing else is
installed for a kind of link, the system may take the app by itself.

How the user chooses it:

- **macOS, `.torrent`:** select a file in the Finder, *File > Get Info*, *Open
  with*, and then *Change All*
  ([Apple](https://support.apple.com/guide/mac-help/choose-an-app-to-open-a-file-on-mac-mh35597/mac)).
- **macOS, links:** we know of no place in the system settings for magnet
  links. A program can
  [ask macOS for it](https://developer.apple.com/documentation/appkit/nsworkspace/setdefaultapplication(at:toopenurlswithscheme:completion:)),
  and the app does not do that yet.
- **Linux:** in the settings of the desktop, or in a terminal:

  ```sh
  xdg-mime default io.github._1mrnewton.allmediadownloader.desktop \
      x-scheme-handler/magnet application/x-bittorrent
  xdg-mime query default x-scheme-handler/magnet
  ```

- **Windows:** *Settings > Apps > Default apps*, see
  [its README](windows/README.md#links-and-files).

**The app's own links** are for web pages and scripts:
`allmedia:add?url=https%3A%2F%2Fexample.org%2Fa.zip` shows the window with that
link in its field, and the user decides about the rest. Any page can have such a
link, so it never starts, changes or removes a download, and it leaves a field
alone that has text in it. `allmedia:` shows the window. `url` is there once, is
percent-encoded, and is an `http`, `https` or `magnet` link. Everything else is
refused in one sentence. `apps/allmedia-desktop/src/open_links` reads them.

### The extension

As long as the extension is in no store, the user shows its folder to the
browser, and "Set up…" in the settings says how. So every package has that
folder beside the app: `browser-extension/chromium` for Chrome, Edge and
Chromium, and `browser-extension/firefox`, whose manifest has other keys.
`extension.py` writes both. The app looks for them in
`apps/allmedia-desktop/src/browsers/folder.rs`, and in a build from cargo it
takes the folder of the repository.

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

`CONTAINS` in the script has what a crate builds into itself without its
licence files saying so, SQLite and FreeType. FreeType is only in a program for
Linux, and there only if the system that built it had none that is new enough;
its licence is in the file either way. It wants to be named with the year of its
version, so a new `freetype-sys` is read again.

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
works with it. It has one entitlement, `macos/app.entitlements`: to shut down
the computer after the last download it asks System Events, and macOS asks the
user for leave with the words in `Info.plist`. **That was not tried**, neither
with the ad-hoc signature nor with a real one.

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

## The code for Windows and Linux, on a Mac

```sh
packaging/check-systems.sh
```

For each crate and app it says whether it compiles for Windows and Linux, with
its tests and without a warning, and whether the icon and the version get into a
program for Windows. It starts nothing there, so it finds a slip in code that a
Mac never compiles, and no fault in what that code does. It is not a part of CI.
What it needs and leaves out is written at its top.

## Windows

`windows/package.ps1` makes an `.msi` for the user who starts it, with the app,
the native host, the extension, and the links and files as above. It needs
Windows. [`windows/README.md`](windows/README.md) has what the installer does,
what was checked of it on a Mac, and the steps to make and try it on Windows.

## Linux

```sh
packaging/linux/package.sh <folder with the programs> <x86_64 | aarch64>
```

The programs come from a Linux machine. The script only reads them and puts
files together, so it runs on any system. It needs Python, Rust with the
standard library for that target, for the licences, and `appimagetool` for the
AppImage. It installs nothing and downloads nothing. All of it goes to
`target/package/<version>-linux-<arch>`:

| Result | What it is |
|---|---|
| `allmediadownloader_<version>_<amd64 or arm64>.deb` | For Debian, Ubuntu and what is made from them |
| `AllMediaDownloader-<version>-<arch>.AppDir` | The folder that the AppImage is made of |
| `AllMediaDownloader-<version>-<arch>.AppImage` | One file for every other distribution |

Without `appimagetool` it makes the first two, says where to get it, and ends
with an error. Set `APPIMAGETOOL` to its path, or have it on the `PATH`. That
program in turn fetches the small runtime that starts an AppImage, unless
`APPIMAGETOOL_RUNTIME_FILE` names one.

The same programs at the same commit give the same `.deb`, byte for byte.
`SOURCE_DATE_EPOCH` sets another date than the commit's.

To see it work without Linux:

```sh
packaging/linux/stand_in.py x86_64 target/stand-ins
packaging/linux/package.sh target/stand-ins x86_64
```

### In the packages

```text
/usr/lib/allmediadownloader/allmedia              the app
/usr/lib/allmediadownloader/allmedia-native-host  started by the browser, finds the app beside it
/usr/lib/allmediadownloader/browser-extension/    the extension, as on macOS
/usr/bin/allmedia                                 a link to the app
/usr/share/applications/<id>.desktop
/usr/share/icons/hicolor/…/apps/<id>.png, .svg
/usr/share/doc/allmediadownloader/copyright       the licences
/usr/lib/mozilla/native-messaging-hosts/app.allmedia.host.json    only in the .deb
```

- **The id** is `io.github._1mrnewton.allmediadownloader`, `LINUX_ID` in
  `apps/allmedia-desktop/src/main.rs`; the script reads it there. The other
  systems have it without the `_`. A part of a
  [D-Bus name](https://dbus.freedesktop.org/doc/dbus-specification.html) must
  not begin with a digit, and the
  [rules for the `.desktop` file](https://specifications.freedesktop.org/desktop-entry/latest/file-naming.html)
  want a `_` before it. Wayland finds the icon of a window by the name of that
  file, and X11 by its `StartupWMClass`: gpui gives both the app's id.
- **It can open magnet links, `.torrent` files and its own links**, see
  [above](#links-and-files). `OPENS` in `package.sh` has the words, the same as
  on macOS, and with `OPENS=` in front of the command the packages do without.
- **No script runs when it is installed.** Debian refreshes its lists of apps
  and icons by itself.
- **The maintainer** is `MAINTAINER` in `package.sh`. Debian wants an address;
  the one that is there takes no mail.
- **There is no page for software shops** (AppStream), so `appimagetool` is
  told not to look for one. It belongs with Flatpak, which wants it too.

### What it needs from the system

`programs.py` reads the libraries out of the programs, and the oldest glibc
they start with, and writes `Depends` from that. One that is not in its table
stops the script. The table says where each comes from:

| Debian package | Who needs it | Source |
|---|---|---|
| `libc6`, `libgcc-s1` | Rust's standard library | the programs |
| `libxcb1` | gpui on X11 | gpui's feature `x11`: x11rb. `ci.yml` installs its `-dev` |
| `libxkbcommon0`, `libxkbcommon-x11-0` | gpui's keyboard | gpui's features `x11` and `wayland`: xkbcommon. `ci.yml`, too |
| `libfreetype6` or `libstdc++6` | gpui's fonts: the system's FreeType where the build finds 24.3.18 or later, otherwise a copy built in, as C++ | zed-font-kit: `build.rs` of freetype-sys |
| `libwayland-client0` | gpui on Wayland, opened when it starts | gpui's `Cargo.toml`: wayland-backend with `dlopen` |
| `libvulkan1` | gpui draws with it, opened when it starts | blade-graphics: ash |
| `ca-certificates` | every `https` link | reqwest: rustls-platform-verifier, rustls-native-certs |

The last three don't show in the programs, so they are a list in the script.
`Recommends` has what the app works without, though not well: a Vulkan driver
(`mesa-vulkan-drivers` or another; a machine can bring its own), and
`xdg-desktop-portal` and `xdg-utils`, by which gpui shows the file dialog and
opens links. `Suggests` has `ffmpeg`.

An AppImage leaves to the system what is on
[the list of what every desktop has](https://github.com/AppImageCommunity/pkg2appimage/blob/master/excludelist).
`libxkbcommon.so.0`, `libxkbcommon-x11.so.0` and `libxcb-xkb.so.1`, which the
second needs, are not on it, so they come along: from the folder `lib` beside
the programs, each with its licence as `<library>.copyright`. The programs look
there because they are linked with an `rpath`. libvulkan is not on the list
either and is left to the system, because it comes with the driver.

### The browsers

The `.deb` has the native host's manifest **for Firefox**. Our add-on has an
id of its own (`allmedia@1mrnewton.github.io`), and the host is always in the
same place, so one file is right for everybody.

**Chrome, Chromium and Edge get none yet.** They let an extension in by an id
that comes from its key in the store, or from its folder when it is loaded
unpacked. There is no key yet, so no file could name the right one. Once the
extension is in the store, its id goes into a file in
`/etc/opt/chrome/native-messaging-hosts`,
`/etc/chromium/native-messaging-hosts` and
`/etc/opt/edge/native-messaging-hosts`. Until then the host writes it for one
user, when the settings of the app tell it to ("Set up…") or by hand:

```sh
/usr/lib/allmediadownloader/allmedia-native-host install --browser chrome --id <extension id>
```

**An AppImage** lies in another folder each time it runs, and a manifest needs
a path that stays. The same goes for the folder of the extension, so "Set up…"
says that it can't be done from there. For the host there is a way by hand: a
link to the AppImage with its name is the host:

```sh
ln -s ~/Apps/AllMediaDownloader-….AppImage ~/.local/bin/allmedia-native-host
~/.local/bin/allmedia-native-host install --browser firefox \
    --id allmedia@1mrnewton.github.io --host-path ~/.local/bin/allmedia-native-host
```

### Not tried on Linux

Nobody has built, installed or started any of this on Linux. What was done on a
Mac, with stand-ins: the `.deb` was read with `ar` and `tar`, its entry for the
menu was compared with the specification, and the AppDir with what
`appimagetool` looks for in its source. `dpkg`, `desktop-file-validate` and
`appimagetool` have not seen them. The `Depends` come from reading the crates.

These are the steps, one by one, in this repository. A glibc only works
upwards, so build on the oldest system that is to be served: Ubuntu 22.04 has
2.35. Build on each kind of processor for itself.

1. What the build needs, and Rust from <https://rustup.rs>:

   ```sh
   sudo apt install build-essential git python3 file desktop-file-utils \
       libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
   ```

2. The tests of this folder, now with the tools of Linux:

   ```sh
   python3 packaging/test_licences.py
   python3 packaging/test_extension.py
   python3 packaging/linux/test.py
   ```

3. The programs. The first line keeps what turns a crash report into lines of
   code, and the second replaces the paths of this machine and lets the
   programs look for libraries beside themselves:

   ```sh
   export CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=line-tables-only
   export RUSTFLAGS="--remap-path-prefix=$PWD=/allmedia --remap-path-prefix=$HOME/.cargo=/cargo --remap-path-prefix=$(rustc --print sysroot)=/rust -C link-arg=-Wl,--disable-new-dtags,-rpath,\$ORIGIN/lib"
   cargo build --release --locked --bins -p allmedia-desktop -p allmedia-native-host
   ```

4. What a crash report needs goes into a file of its own. **Keep
   `allmedia.debug` for every release**, as the `.dSYM` on macOS:

   ```sh
   mkdir -p target/linux/lib
   for program in allmedia allmedia-native-host; do
       objcopy --only-keep-debug target/release/$program target/linux/$program.debug
       objcopy --strip-all --add-gnu-debuglink=target/linux/$program.debug \
           target/release/$program target/linux/$program
   done
   ```

   `nm target/linux/allmedia.debug | grep on_panic` and
   `addr2line -Cife target/linux/allmedia.debug 0x…` then stand for `nm` and
   `atos` in `crates/allmedia-log/README.md`.

5. The libraries for the AppImage, with their licences:

   ```sh
   for pair in libxkbcommon.so.0:libxkbcommon0 libxkbcommon-x11.so.0:libxkbcommon-x11-0 \
       libxcb-xkb.so.1:libxcb-xkb1; do
       cp -L "/usr/lib/$(uname -m)-linux-gnu/${pair%:*}" target/linux/lib/
       cp "/usr/share/doc/${pair#*:}/copyright" "target/linux/lib/${pair%:*}.copyright"
   done
   ```

6. `appimagetool` for this processor from
   <https://github.com/AppImage/appimagetool/releases>, and then the packages:

   ```sh
   chmod +x ~/Downloads/appimagetool-$(uname -m).AppImage
   APPIMAGETOOL=~/Downloads/appimagetool-$(uname -m).AppImage \
       packaging/linux/package.sh target/linux "$(uname -m)"
   cd target/package/*-linux-"$(uname -m)"
   ```

   If it says that a program has a path of this machine in it, the flags of
   step 3 miss one: add a `--remap-path-prefix` for it.

7. What Debian says about the package, before it is installed:

   ```sh
   dpkg-deb --info allmediadownloader_*.deb
   dpkg-deb --contents allmediadownloader_*.deb
   desktop-file-validate AllMediaDownloader-*.AppDir/*.desktop
   ldd AllMediaDownloader-*.AppDir/usr/lib/allmediadownloader/allmedia
   ```

   `ldd` must name no library as "not found", and the three of step 5 in the
   AppDir.

8. Install it and start it. It is right when the app is in the menu with its
   icon, the window shows the same icon in the dock or the task bar, on Wayland
   and on X11, a file dialog opens in the settings, and an `https` file
   downloads:

   ```sh
   sudo apt install ./allmediadownloader_*.deb
   allmedia --version
   allmedia
   ```

9. Links and files. Before the package was installed, `xdg-mime query default
   x-scheme-handler/magnet` named another program or nothing. If it was
   another, it still does. Then choose the app as [above](#links-and-files): a
   click on a magnet link in a browser and a double click on a `.torrent` file
   open it, also when it is closed or its window is hidden. The last line fills
   its field and starts nothing:

   ```sh
   xdg-open 'allmedia:add?url=https%3A%2F%2Fexample.org%2Fa.zip'
   ```

10. The manifest for Firefox: load the extension there, and it finds the app
    without `install`. Firefox as a Snap or a Flatpak may not be allowed to.

11. Take it off again. `dpkg -L allmediadownloader` must know nothing any more,
    and the downloads and the data folder must still be there:

    ```sh
    sudo apt remove allmediadownloader
    dpkg -L allmediadownloader
    ```

12. The AppImage, on this system and on one that is no Debian. The second line
    starts the native host through a link and must print its help:

    ```sh
    ./AllMediaDownloader-*.AppImage
    ln -s "$PWD"/AllMediaDownloader-*.AppImage /tmp/allmedia-native-host && /tmp/allmedia-native-host --help
    ```

Nothing is signed: a `.deb` for download has no signature that `apt` would look
at, and an AppImage needs none.
