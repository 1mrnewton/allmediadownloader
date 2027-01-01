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
| `extension.wxs` | The folder of the browser extension in it |
| `opens/` | The links and files that Windows may offer the app for, each a part of its own |
| `capabilities.wxs` | The app in "Default apps". It goes in with the first part of `opens/` |
| `resource.rs` | Puts the icon and the version into the two programs, for their `build.rs` |
| `sources.py` | Fills in the version, name, id and address of the app and the files of the extension, and adds the parts that are on |
| `icon/` | `AllMedia.ico`, the PNGs in it, and `make.py`, which draws them |
| `test.py` | What can be checked without Windows: `python3 packaging/windows/test.py` |

## What it installs

```text
%LOCALAPPDATA%\Programs\All Media Downloader\
    allmedia.exe                the app
    allmedia-native-host.exe    started by the browser, finds the app beside it
    browser-extension\          what "Set up…" in the settings shows to the user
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
- **It starts the app after an update that the app has begun**, and never
  otherwise. Before the app hands over its `.msi` and ends, it writes `1` to
  `StartAfter` in `HKEY_CURRENT_USER\Software\AllMediaDownloader\Update`
  (`apps/allmedia-desktop/src/updates/exchange.rs`). The installer looks for it
  ([`RegistrySearch`](https://docs.firegiant.com/wix/schema/wxs/registrysearch/))
  and starts `allmedia.exe` once all is in place, which for a program that it
  has just installed can't be before
  [`InstallFinalize`](https://learn.microsoft.com/en-us/windows/win32/msi/custom-action-type-18),
  and [does not wait for its end](https://learn.microsoft.com/en-us/windows/win32/msi/custom-action-return-processing-options).
  The app removes the key at its next start. If the update fails, nothing
  starts, and the version that came back is opened by hand.
- **Uninstalling leaves the downloads and the data** (`%APPDATA%\AllMediaDownloader`)
  where they are. It takes away the files above, the shortcut, and what the
  installer wrote to the registry.
- **It puts the app on the list for magnet links, `.torrent` files and its own
  links**, see [below](#links-and-files).
- **It has the native host take its entries out of the browsers**, by calling
  `allmedia-native-host uninstall --browser …` for each of the four. That
  removes only what `allmedia-native-host install` has written
  ([its README](../../apps/allmedia-native-host/README.md#manifests)). The
  installer does not write these entries itself, because it does not know the
  extension's id in Chrome, which is not in the store.
- **Never change a GUID** in the `.wxs` files after the first release.

## Links and files

`$Opens` in `package.ps1` has the names of the parts of `opens/` that go in: all
three, as on the other systems. `OPENS` in the environment stands in for it, and
`none` there leaves all of them out.

- **Magnet links and `.torrent` files.** The app is one to choose, in *Open
  with* and in *Default apps*. What opened them before goes on doing so, and no
  key that another program may have is written.
- **The app's own links**, `allmedia:`, which [the README above
  this](../README.md#links-and-files) describes. Nobody else has that scheme, so
  the installer writes the key `Software\Classes\allmedia`, which Windows wants
  before it starts a program for a scheme
  ([Microsoft](https://learn.microsoft.com/en-us/previous-versions/windows/internet-explorer/ie-developer/platform-apis/aa767914(v=vs.85))).

The user chooses the app in *Settings > Apps > Default apps*: search for
`.torrent` or for `magnet` there, or select All Media Downloader in the list and
then the type
([Microsoft](https://support.microsoft.com/windows/apps/change-default-apps-in-windows)).
No program can do that for them.

A link comes to the app on its command line, between quotes. A page can write a
quote into its link and put something behind it. So with one of our own links
the app takes no notice of anything else on the line, and behind a magnet link
it takes only other magnet links (`apps/allmedia-desktop/src/open_links`).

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
of source. That was not tried either. Its number then has to stand in
`$WixVersion` in `package.ps1` and in the commands of [step 2](#the-owners-steps),
which `test.py` compares. The line `wix eula accept wix7` in that step is for
WiX 7 alone and goes.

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
   - the two programs, `Licences.txt` and `browser-extension` with its folders
     `chromium` and `firefox` are in the folder above;
   - *Settings > Apps > Installed apps* has it once, with its icon and version.
6. **Start it** from the Start menu. To look at:
   - there is no black window beside the app;
   - it downloads a file, and still has it in the list after a restart;
   - the icon of the window and in the taskbar (see
     [what the programs need](#what-the-programs-need));
   - *Settings > Browser* has a line for each browser of this computer that it
     knows, and "Set up…" for Edge gets to "Connected" with the extension from
     that folder.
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
9. **Uninstall it.** Before that, give it something to clean up. `abc` stands
   in for the id of an extension:

   ```powershell
   $native = "$env:LOCALAPPDATA\Programs\All Media Downloader\allmedia-native-host.exe"
   & $native install --browser edge --id abc
   $key = 'HKCU:\SOFTWARE\Microsoft\Edge\NativeMessagingHosts\app.allmedia.host'
   Get-Content (Get-ItemProperty $key).'(default)'
   ```

   The last line has to show a manifest with the path of that program. Then
   uninstall the app in *Installed apps*, or with a log:

   ```powershell
   msiexec /x AllMediaDownloader-0.1.1-x64.msi /l*v uninstall.log
   ```

   To look at:
   - its folder, the entry in the Start menu and the key
     `HKEY_CURRENT_USER\Software\AllMediaDownloader` are gone;
   - the downloads and `%APPDATA%\AllMediaDownloader` are still there;
   - the key of Edge from the lines above is gone, and so is
     `%LOCALAPPDATA%\AllMediaDownloader`;
   - `uninstall.log` has lines with `WixQuietExec` for the browsers: for Edge
     what was removed, and for each of the other three that there is nothing.
     No window came up for them.
10. **Links and files.** With another torrent program installed before the app.
    To look at:
    - that one still opens magnet links and `.torrent` files;
    - *Open with* of a `.torrent` file has the app, and so has
      *Settings > Apps > Default apps*, for `.torrent`, `magnet` and `allmedia`.
      Once it is chosen there, a click on a magnet link in a browser opens the
      app, also when it is closed or its window is hidden;
    - whether a click on `magnet:` offers the app when no other program is
      there. If not, that scheme needs a key of its own in `Software\Classes`,
      which may be written only if nobody else has it;
    - the first line shows the window with the link in its field, and nothing in
      the list. The second does no more than the first, in spite of what is
      behind the quote:

      ```powershell
      Start-Process 'allmedia:add?url=https%3A%2F%2Fexample.org%2Fa.zip'
      Start-Process 'allmedia:add?url=https%3A%2F%2Fexample.org%2Fa.zip" "https://example.org/b.zip'
      ```

    - all of it is gone after uninstalling, and what was chosen in *Default
      apps* is asked for again;
    - with `$env:OPENS = 'none'` before step 4 none of this is in the installer.
11. **The options.** The app has no console, so in a terminal these print
    nothing. They do where the output goes on, and Windows PowerShell then also
    waits for the exit code. The numbers have to be 0 and 2:

    ```powershell
    $app = "$env:LOCALAPPDATA\Programs\All Media Downloader\allmedia.exe"
    & $app --version | Out-String; $LASTEXITCODE
    & $app --nonsense 2>&1 | Out-String; $LASTEXITCODE
    ```
12. **The start after an update.** With the app installed and closed. The first
    line stands in for the app, which does this by itself when its "Restart" is
    pressed:

    ```powershell
    New-Item 'HKCU:\Software\AllMediaDownloader\Update' -Force | New-ItemProperty -Name StartAfter -Value 1
    msiexec /i AllMediaDownloader-0.1.1-x64.msi /l*v update.log
    ```

    To look at:
    - the app comes up by itself at the end, once, and the installer's window
      goes without waiting for it;
    - after that the key `Update` is gone. So far that is done only by a version
      with the key and the address of the updates in it
      (`apps/allmedia-desktop/src/updates/built_in.rs`): with any other, remove
      it by hand;
    - the same `.msi` without the first line starts nothing, and neither does
      uninstalling with it.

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
- every file of the browser extension is in it, in the folder that the browser
  looks for it in. A new folder of the extension stops `sources.py` until it has
  a component in `extension.wxs`;
- uninstalling calls the native host once for each browser it knows, while it is
  still there, and a new version does not call it;
- the app is started after `InstallFinalize`, only with the value that the app
  writes before an update, under the same names as in its source, and not when
  it is uninstalled;
- the version is that of the workspace, in three numbers. The id of the
  shortcut is that of the app;
- two rules of Windows Installer for a user's own folders:
  [ICE38](https://learn.microsoft.com/en-us/windows/win32/msi/ice38) and
  [ICE64](https://learn.microsoft.com/en-us/windows/win32/msi/ice64);
- the parts of `opens/` that are on are those of the other systems. Each adds
  exactly its values, none of them where another program has its own, and
  without them nothing about links or files is left;
- the `.ico` has its eight sizes, each a PNG of that size and as `make.py`
  draws it;
- `package.ps1` is plain ASCII without tabs, its brackets and strings have an
  end, and the files it names are there. What it says to do about WiX is in the
  steps above;
- broken copies of most of these are found out.

By hand: `packaging/licences.py --target x86_64-pc-windows-msvc` finds a
licence for all 383 crates by others that the two programs have on Windows.

By `packaging/check-systems.sh`, with the GNU tools for Windows
(`x86_64-pc-windows-gnu`) and not with Microsoft's, as `package.ps1` has them:

- all crates and both programs compile, with their tests and without a warning;
- the native host has its icon and its version in it.

By hand on 30 December 2026, a debug build of the desktop app with the same
tools: it builds, and its file has the icon with the number 1, the eight
pictures of the `.ico`, and the right name and version.

## Not tried on Windows

All the rest. Above all:

- whether WiX takes the sources, and what its check says. Two warnings are
  expected: ICE91, because the files go to a user's own folder, and ICE61,
  because a version replaces its equal;
- whether PowerShell takes the script, and whether WiX answers it as expected
  when its licence is not accepted or its extension is missing. That was read in
  the source of 7.0.1;
- the build itself, and the app: neither is known to have worked on Windows;
- the icon and the version with Microsoft's `rc.exe`, and in the desktop app
  beside the manifest of gpui;
- the native host's entries in the real registry;
- the C runtime inside of the programs (`crt-static`), with everything that is
  written in C and built into them;
- the start of the app after an update: that the installer finds the value, and
  that the app then comes up in front and as the user;
- installing, notifications, upgrading, uninstalling, "Open with",
  "Default apps", links, and the options in a terminal;
- signing.

## What the programs need

`allmedia.exe` opens **no console window** in a release build:
`apps/allmedia-desktop/src/main.rs` has `windows_subsystem = "windows"`. So it
has no console to print to either: what `--help` and `--version` answer is seen
only if it goes to a file or to another program. The exit code is there. The
native host is a console program on purpose, since the browser talks to it over
stdin and stdout.

Both programs have **their icon and their version** in them:

- Without the icon the window, the taskbar and *Open with* show the picture
  Windows has for any program. gpui 0.2.2 takes the one with the number 1
  (`src/platform/windows/platform.rs`, `load_icon`), so it has to be that one.
- Without the version SignPath will not sign. Its
  [terms](https://signpath.org/terms) want the name and the version of the
  product in every signed file. `package.ps1` warns if it is missing.

`resource.rs` writes both, and the `build.rs` of each app calls it with the
name of its program. The crate `embed-resource` (MIT) hands them to `rc.exe`.
gpui brings that crate as well. gpui also brings the manifest, and a second one
would be in its way.

Cargo picks the crates of a build script by the computer that builds. So this
one is there on Windows by itself and nowhere else, and a Mac builds the app
for macOS without it. Whoever builds for Windows on a Mac or on Linux adds
`--features cross-resource`; without that the program has neither, and the
build says so.

What was checked of this is [above](#checked-here).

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
