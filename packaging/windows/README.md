# The Windows installer

The sources of an `.msi` and the script that makes it.

> **Nothing here has run on Windows.** It was written on a Mac, where there is
> no WiX and no PowerShell. [Checked here](#checked-here) and
> [not tried on Windows](#not-tried-on-windows) say what that means. The first
> run is the owner's: [the steps](#the-owners-steps).

| File | What it is |
|---|---|
| `package.ps1` | Builds the programs and makes the `.msi` |
| `allmedia.wxs` | What the installer does |
| `opens/` | Links and files Windows may offer the app for, each a part of its own, none in use yet |
| `capabilities.wxs` | The app in "Default apps". It goes in with the first part of `opens/` |
| `sources.py` | Fills in the version, name, id and address of the app, and adds the parts that are on |
| `icon/` | `AllMedia.ico`, the PNGs in it, and `make.py`, which draws them |
| `test.py` | What can be checked without Windows: `python3 packaging/windows/test.py` |

## What it installs

```text
%LOCALAPPDATA%\Programs\All Media Downloader\
    allmedia.exe                the app
    allmedia-native-host.exe    started by the browser, finds the app beside it
    Licences.txt
Start menu: All Media Downloader
```

- **For the user who starts it**, without administrator rights. There is no
  installer for all users of a computer.
- **It asks nothing.** A double click installs it, with a bar and nothing to
  choose.
- **The shortcut has an `AppUserModelID`**, the `APP_ID` in
  `apps/allmedia-desktop/src/main.rs`. Without it Windows shows no notification
  of the app ([Microsoft](https://learn.microsoft.com/en-us/windows/win32/shell/enable-desktop-toast-with-appusermodelid),
  `crates/allmedia-notify/README.md`).
- **A new version replaces the old one**, whose `UpgradeCode` it shares. If it
  can't be installed, the old one comes back. An older version is refused.
  Windows Installer compares three numbers, so 1.0.0-beta.2, 1.0.0-beta.1 and
  1.0.0 are the same to it, and each replaces the other.
- **Uninstalling leaves the downloads and the data** (`%APPDATA%\AllMediaDownloader`)
  where they are. It takes away the files above, the shortcut, and what the
  installer wrote to the registry.
- **It has the native host take its entries out of the browsers**, by calling
  `allmedia-native-host uninstall --browser …` for each of the four. *Today
  that does nothing*: on Windows the program answers that this is up to the
  installer. No harm is done by that as long as nothing writes these entries,
  and nothing does. Whoever teaches the program `install` on Windows has to
  teach it `uninstall` too, and then this call is right. The installer does not
  write them because it does not know the extension's id in Chrome, which is
  not in the store.
- **Never change a GUID** in the `.wxs` files after the first release.

## Why WiX

Read on 26 December 2026:

| | WiX Toolset | NSIS |
|---|---|---|
| Version | [7.0.1](https://github.com/wixtoolset/wix/releases), 26 October 2026 | [3.13](https://nsis.sourceforge.io/Download), 27 September 2026 |
| Makes | `.msi` | `.exe` |
| Licence of the source | Microsoft Reciprocal License | [zlib/libpng, with parts under the bzip2 licence and the CPL 1.0](https://nsis.sourceforge.io/License) |
| Terms of the program | [Open Source Maintenance Fee](https://docs.firegiant.com/wix/osmf/), see below | none besides the licence |

The terms of WiX 7, from its [EULA](https://github.com/wixtoolset/wix/blob/main/OSMFEULA.txt)
and [FAQ](https://docs.firegiant.com/wix/osmf/faq/):

- A fee is owed by who uses the programs of the project "as part of
  revenue-generating activities" **and** has a gross revenue of 10,000 US
  dollars a year or more. All others owe nothing.
- Everybody has to accept the EULA before the first build, also who owes
  nothing. Without that WiX stops with `WIX7015`. **This is an agreement, so the
  owner reads and accepts it.** `package.ps1` never does.
- A program that is given away counts as well if it serves something that earns
  money, with advertising or paid services for example. When this project
  begins to earn, this has to be read again.
- Who installs an `.msi` made with WiX owes nothing.

This project is free and earns nothing, so the terms fit. WiX was taken over
NSIS because Windows Installer brings what an NSIS script has to do by itself:
replacing a version, going back when that fails, and uninstalling. The updater
(`crates/allmedia-update`) also expects an `.msi`.

If the EULA is not acceptable, [5.0.2](https://github.com/wixtoolset/wix/releases/tag/v5.0.2)
of October 2024 is the last version without a fee, and it reads the same kind
of source. `$WixVersion` in `package.ps1` is the only place to change, and
that was not tried either.

## The owner's steps

On a computer with Windows 10 or 11, 64 bit, in PowerShell and not as
administrator.

1. **Install what it builds with:**
   - [Git](https://git-scm.com/downloads/win);
   - [Rust](https://rustup.rs), for `x86_64-pc-windows-msvc`;
   - [Build Tools for Visual Studio](https://visualstudio.microsoft.com/downloads/),
     with the workload *Desktop development with C++*. It has the linker, and
     the Windows SDK with `rc.exe` and `fxc.exe`;
   - [Python](https://www.python.org/downloads/windows/) 3.9 or later, added to `PATH`;
   - the [.NET SDK 10](https://dotnet.microsoft.com/download/dotnet/10.0),
     which has [support until November 2028](https://dotnet.microsoft.com/platform/support/policy/dotnet-core).
     WiX 7 is built for .NET 8, whose support ended on 10 November 2026, and
     [starts on a later one as well](https://github.com/wixtoolset/wix/blob/v7.0.1/src/wix/wix/wix.csproj)
     (`RollForward`).
2. **Install WiX.** In a new window. The third line accepts the EULA named
   above, so read it first:

   ```powershell
   dotnet tool install --global wix --version 7.0.1
   wix --version
   wix eula accept wix7
   wix extension add --global WixToolset.Util.wixext/7.0.1
   ```

3. **Get the source** into a folder with a short path, because a build makes
   long ones. Git asks for the login to GitHub as long as the repository is
   private:

   ```powershell
   git clone --branch dev https://github.com/1mrnewton/allmediadownloader C:\amd
   cd C:\amd
   ```

4. **Make the installer.** It stops at the first thing that is missing and says
   what to do:

   ```powershell
   powershell -ExecutionPolicy Bypass -File packaging\windows\package.ps1
   ```

   The result is `target\package\0.1.0-x64\AllMediaDownloader-0.1.0-x64.msi`,
   and beside it a `.pdb` for each program. **Keep those for every release**:
   without them the numbers in a crash report mean nothing.
5. **Install it**, best on a computer that has none of step 1, such as
   [Windows Sandbox](https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/).
   A double click will do. This also writes down what happens:

   ```powershell
   msiexec /i AllMediaDownloader-0.1.0-x64.msi /l*v install.log
   ```

   To look at:
   - Windows does not ask for an administrator. A copy that came over the
     internet brings a warning of an unknown publisher, as long as it is not
     signed;
   - the two programs and `Licences.txt` are in the folder above;
   - *Settings > Apps > Installed apps* has it once, with its icon and version.
6. **Start it** from the Start menu. To look at:
   - there is no black window beside the app;
   - it downloads a file, and still has it in the list after a restart;
   - the icon of the window and in the taskbar (see
     [what the programs need](#what-the-programs-need)).
7. **Notifications.** The first line has to show the app with the id
   `io.github.1mrnewton.allmediadownloader`. The others show a notification
   under the name and icon of the app, in Windows PowerShell and not in
   PowerShell 7:

   ```powershell
   Get-StartApps 'All Media Downloader'

   $id = 'io.github.1mrnewton.allmediadownloader'
   $toasts = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
   $xml = $toasts::GetTemplateContent('ToastText01')
   [void]$xml.GetElementsByTagName('text')[0].AppendChild($xml.CreateTextNode('It works'))
   $toasts::CreateToastNotifier($id).Show([Windows.UI.Notifications.ToastNotification]::new($xml))
   ```

8. **Upgrade.** Write `version = "0.1.1"` below `[workspace.package]` in
   `Cargo.toml`, run `cargo update --workspace` and step 4 again, and install
   the result over the old one. Do it once with the app closed and once while
   it runs. To look at:
   - what Windows says about the running app, and whether the new version is
     there afterwards without a restart of the computer;
   - *Installed apps* still has it once, now as 0.1.1;
   - the list of downloads is still there, and so is a shortcut on the taskbar;
   - the `.msi` of 0.1.0 refuses, and says that a newer version is installed.

   `git checkout Cargo.toml Cargo.lock` puts the version back.
9. **Uninstall it** in *Installed apps*, or with a log:

   ```powershell
   msiexec /x AllMediaDownloader-0.1.1-x64.msi /l*v uninstall.log
   ```

   To look at:
   - its folder, the entry in the Start menu and the key
     `HKEY_CURRENT_USER\Software\AllMediaDownloader` are gone;
   - the downloads and `%APPDATA%\AllMediaDownloader` are still there;
   - `uninstall.log` has four lines with `WixQuietExec` for the browsers, each
     with the answer that this is up to the installer, and no window came up
     for them.
10. **Links and files**, only when the app takes them. Until then this shows
    the entries, and a click on one may do nothing useful:

    ```powershell
    $env:OPENS = 'magnet torrent amd'
    powershell -ExecutionPolicy Bypass -File packaging\windows\package.ps1
    ```

    To look at, with another torrent program installed before:
    - that one still opens magnet links and `.torrent` files;
    - *Open with* of a `.torrent` file has the app, and so has
      *Settings > Apps > Default apps*;
    - whether a click on `amd://` and `magnet:` offers the app when no other
      program is there. If not, the scheme needs a key of its own in
      `Software\Classes`;
    - all of it is gone after uninstalling.

What does not work belongs on the team's board, with the log.

## Checked here

On a Mac, by `test.py`, which reads the files as WiX will get them:

- the `.wxs` files are well-formed, with every choice of parts. Each element
  and attribute in them is in the [schema](https://docs.firegiant.com/wix/schema/wxs/)
  as it was read on 26 December 2026. Ids are there once, and what is named is
  there;
- GUIDs are well-formed and different, and the `UpgradeCode` and that of each
  component are still the first ones;
- the installer takes the files that `package.ps1` makes and no others, and the
  programs among them are those of the packages that it builds;
- uninstalling calls the native host once for each browser it knows, while it is
  still there, and a new version does not call it;
- the version is that of the workspace, in three numbers. The id of the
  shortcut is that of the app;
- two rules of Windows Installer for a user's own folders:
  [ICE38](https://learn.microsoft.com/en-us/windows/win32/msi/ice38) and
  [ICE64](https://learn.microsoft.com/en-us/windows/win32/msi/ice64);
- the parts of `opens/` are off. With one on, exactly its values are added, and
  none of them is where another program has its own;
- the `.ico` has its eight sizes, each a PNG of that size and as `make.py`
  draws it;
- `package.ps1` is plain ASCII without tabs, its brackets and strings have an
  end, and the files it names are there. What it says to do about WiX is in the
  steps above;
- a broken copy of each of these is found out.

By hand: `packaging/licences.py --target x86_64-pc-windows-msvc` finds a
licence for all 383 crates by others that the two programs have on Windows.

Also by hand, the lines for the icon and the version in
[what the programs need](#what-the-programs-need), in a copy of the source and
with the GNU tools for Windows (`x86_64-pc-windows-gnu`). The native host was
built with them. The desktop app can't be built for Windows here, so an empty
program stood in for it. Read back out of both files: the icon has the number 1
and the eight pictures of the `.ico`, and the name and version are right. `cargo
clippy` has nothing to say about the lines, no crate is new, and a build for the
Mac is as before.

## Not tried on Windows

All the rest. Above all:

- whether WiX takes the sources, and what its check says. Two warnings are
  expected: ICE91, because the files go to a user's own folder, and ICE61,
  because a version replaces its equal;
- whether PowerShell takes the script, and whether WiX answers it as expected
  when its licence is not accepted or its extension is missing. That was read in
  the source of 7.0.1;
- the build itself, and the app: neither is known to have worked on Windows;
- the lines for the icon and the version with Microsoft's `rc.exe`, and in the
  desktop app beside the manifest of gpui;
- the C runtime inside of the programs (`crt-static`), with everything that is
  written in C and built into them;
- installing, notifications, upgrading, uninstalling, "Open with" and
  "Default apps";
- signing.

## What the programs need

`allmedia.exe` opens **no console window** in a release build:
`apps/allmedia-desktop/src/main.rs` has `windows_subsystem = "windows"`. The
native host is a console program on purpose, since the browser talks to it over
stdin and stdout.

`allmedia.exe` has **no icon and no version** of its own yet. Until it does:

- its window, the taskbar and *Open with* show the picture Windows has for any
  program. The Start menu, *Installed apps* and notifications have the right
  one, from the installer;
- SignPath will not sign it. Its [terms](https://signpath.org/terms) want the
  name and the version of the product in every signed file, so the native host
  needs these as well;
- `package.ps1` warns, and goes on.

gpui 0.2.2 takes the icon with the number 1 out of the program
(`src/platform/windows/platform.rs`, `load_icon`), so it has to be that one.
gpui also brings the manifest, and a second one would be in its way.

These lines add both. They belong to the two apps and are not in yet.

`apps/allmedia-desktop/Cargo.toml` and `apps/allmedia-native-host/Cargo.toml`,
before `[lints]`. The crate (MIT) is in `Cargo.lock` already, by way of gpui.
The next build adds its name there to the two apps, and that has to be
committed too, because `package.ps1` builds with `--locked`:

```toml
[build-dependencies]
# Puts the icon and the version into the program for Windows.
embed-resource = "3.0"
```

`apps/allmedia-desktop/build.rs`, a new file:

```rust
//! Puts the icon and the version into the program for Windows, which shows
//! them. A program can't be signed without a version. For other systems this
//! does nothing.

use std::{env, error::Error, fs, path::Path};

const FILE: &str = "allmedia.exe";
/// What Windows calls the program, in "Open with" and in the Task Manager.
const ABOUT: &str = "All Media Downloader";
const ICON: &str = "../../packaging/windows/icon/AllMedia.ico";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");

    let company = env!("CARGO_PKG_AUTHORS");
    let version = env!("CARGO_PKG_VERSION");
    let numbers = concat!(
        env!("CARGO_PKG_VERSION_MAJOR"),
        ",",
        env!("CARGO_PKG_VERSION_MINOR"),
        ",",
        env!("CARGO_PKG_VERSION_PATCH"),
        ",0"
    );
    // gpui looks for the icon with the number 1. 0x40004 is Windows, and 1 is
    // a program. 0409 and 04B0 are English and Unicode.
    let resource = format!(
        r#"1 ICON "{ICON}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "{company}"
      VALUE "FileDescription", "{ABOUT}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{FILE}"
      VALUE "OriginalFilename", "{FILE}"
      VALUE "ProductName", "All Media Downloader"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 0x04B0
  END
END
"#
    );
    let path = Path::new(&env::var("OUT_DIR")?).join("program.rc");
    fs::write(&path, resource)?;
    // A computer without a resource compiler still builds the program.
    // package.ps1 says when the version is missing.
    embed_resource::compile(&path, embed_resource::NONE).manifest_optional()?;
    Ok(())
}
```

`apps/allmedia-native-host/build.rs` is the same but for two lines:

```rust
const FILE: &str = "allmedia-native-host.exe";
const ABOUT: &str = "All Media Downloader, for browsers";
```

What was checked of these lines is [below](#checked-here).

## Signing

**Not tried.** `SIGN_COMMAND`, at the top of `package.ps1` or in the
environment, is a program or a script that signs, in its place, the file whose
path it is given. It is called for both programs, before they go into the
installer, and then for the installer. After each call Windows has to find the
signature valid.

The SignPath Foundation signs only what an automated build made from the source,
in a way that it can verify
([terms](https://signpath.org/terms), read on 26 December 2026). It can sign the
programs inside of an `.msi` together with it
([an example](https://docs.signpath.io/artifact-configuration/syntax)). A release
then runs `package.ps1` without `SIGN_COMMAND` and hands over the `.msi`.
`SIGN_COMMAND` is for a certificate of one's own.
