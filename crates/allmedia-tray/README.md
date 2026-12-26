# allmedia-tray

The icon in the menu bar (macOS), the notification area (Windows) or the tray
(Linux), and its menu. One interface; the crates that do it on each system do
not show through it.

- **The menu is data.** `TrayState::menu` makes a tree of items from the state
  of the app, with every word and its place. It can be tested without a system.
- **An open menu stays calm.** States can come as fast as they like. The system
  hears of at most one change a second, and only of the items that differ. A
  file that finishes changes the lines of "Recently finished" and takes none
  out, because that would close the menu on macOS (see below).
- **The icon is drawn in code**, on whole pixels, from the geometry of the mark.
  There are no picture files. On macOS it is a template image: black with alpha.
- **Names come from servers**, so they lose their control characters and those
  that turn the direction of text, and a long one is cut in the middle.
- No `unsafe` here, and no global state but the way from the system's click
  handlers, which belong to the whole process, to the one tray there is.

## Use

```rust,ignore
// Inside the closure of gpui's `Application::run`, or later.
let (mut tray, mut events) = Tray::new(&state, Panel::default())?;

// On every change, and after every event:
if let Some(wait) = tray.set(&state) {
    // The last change was less than a second ago. Call `tray.flush()` after
    // `wait`, and again for as long as it returns a time.
}
```

- `Tray::new` works only on the main thread and once the application runs.
  Anywhere else it is an error. A `Tray` cannot be sent to another thread.
- `Error::Unavailable` means a Linux desktop without a tray. The app must end
  when its window is closed then, or nobody could reach it. `is_shown` says
  whether the panel is still there later on.
- Drop the tray when the app ends. Windows leaves the icon of a dead process
  until the pointer moves over it.

`cargo run -p allmedia-tray --example tray` shows it beside a small window,
prints the menu as the system has it and every event, and ends by itself.

## What it rests on

Read in the sources of `tray-icon` 0.29.0, `muda` 0.22.3, `ksni` 0.3.9 and
`gpui` 0.2.2. Line numbers are of those versions.

**macOS: the app's own menu bar and delegate are left alone**

- `tray-icon`, `src/platform_impl/macos/mod.rs`: the icon is a status item
  (l. 73) with a view of its own in the button. The file never touches
  `NSApplication`, its delegate or its main menu. Dropping the icon removes the
  status item (l. 128).
- `muda`, `src/platform_impl/macos/mod.rs`: `setMainMenu` is called in three
  places. Two are `init_for_nsapp` and `remove_for_nsapp` (l. 171, 177), which
  we never call. The third (l. 162) acts only if the application's main menu is
  the very menu that is going. The delegate it sets (l. 98) is that of the menu,
  not of the application.
- The example compares the application's class, menu bar and delegate before the
  tray is made and after it is gone.

**macOS: what closes an open menu**

- `muda` ends the tracking of a menu whenever it drops one of its references to
  it (`src/platform_impl/macos/mod.rs`, l. 112: `cancelTrackingWithoutAnimation`,
  which "dismisses the menu immediately" as AppKit's `NSMenu.h` has it).
  `Submenu::remove_at` makes such references for the time of the call (l. 472),
  so taking an item out of a submenu closes the whole menu.
  `Menu::remove_at` (l. 148) makes none, and neither do putting an item in and
  changing one.
- So the lines of "Recently finished" stay where they are and get another text.
  Which file a line stands for is looked up when it is clicked.
- When there are fewer files than before, the last lines do go, and an open menu
  closes. `muda` has no way to hide an item, and a line for a file that is gone
  would be worse. When it is the user who shortens the list, in the window, the
  menu is closed already. An app that shortens it for another reason should know
  this.
- Counted on 26 December 2026 with a stand-in for that AppKit method: no call
  for five files, a sixth and a seventh, another order, a new speed, and pause
  to resume; two calls for each line that goes. With the menu open on the screen
  it is not tried.

**macOS: where the tray can be made**

- `TrayIcon::new` returns an error on another thread (l. 45). `muda` panics
  there (l. 125), so we look first.
- gpui makes its own kind of application object in `run`, by the first call of
  `sharedApplication`, and stores a pointer in it (`src/platform/mac/platform.rs`,
  l. 486 to 492). If something made a plain `NSApplication` earlier, that object
  would stay and have no place for the pointer. So a tray before `run` is
  refused.
- The closure of `run` is called from `applicationDidFinishLaunching` (l. 1387).
  The run loop has no mode yet at that moment, but the launch is finished, which
  is what we ask for. Asking does not make an application object.

**Windows: the message loop** (read, not tried)

- `tray-icon` makes a hidden window of its own on the thread that calls it
  (`src/platform_impl/windows/mod.rs`, l. 141), and hears of clicks there.
- gpui's loop takes the messages of every window of its thread:
  `GetMessageW(&mut msg, None, 0, 0)` (`src/platform/windows/platform.rs`,
  l. 314). So the tray's window is served if it is made on the main thread.
- While the menu is open, `TrackPopupMenu` runs a loop of its own on that
  thread. gpui's tasks for the main thread arrive as messages and go on.
- `set_icon` can fail while Explorer starts again. The change is tried again
  every second until it works.

**Clicks**

- `muda` turns the tick of a clicked item by itself, before it says that there
  was a click. The tray notes that, and the next `set` puts the tick where the
  state has it.
- Without a handler, `tray-icon` puts every movement of the pointer over the
  icon into a queue without a limit. There is a handler on macOS as well, which
  drops them.

**Linux** (read and type-checked, not tried)

- `ksni` returns an error from `spawn` if there is no tray to show the icon.
- 0.4 is built on zbus 6 and gpui on zbus 5. 0.3.9 shares the one gpui brings.

## New crates

What this crate adds to the lock file, with the licences from their manifests.
All fit the dependency policy.

| Crate | Licence | For |
|---|---|---|
| `tray-icon` 0.29.0 | MIT OR Apache-2.0 | macOS, Windows: the icon |
| `muda` 0.22.3 | Apache-2.0 OR MIT | macOS, Windows: the menu, by `tray-icon` |
| `ksni` 0.3.9 | Unlicense | Linux: the icon and the menu |
| `arc-swap` 1.9.5 | MIT OR Apache-2.0 | below `ksni` |
| `crossbeam-channel` 0.5.17 | MIT OR Apache-2.0 | below `muda` and `tray-icon` |
| `dpi` 0.1.2 | Apache-2.0 AND MIT | below `muda` |
| `keyboard-types` 0.8.3 | MIT OR Apache-2.0 | below `muda` |
| `objc2-core-graphics` 0.3.2 | Zlib OR Apache-2.0 OR MIT | below `tray-icon` |
| `pastey` 0.2.4 | MIT OR Apache-2.0 | below `ksni` |
| `task-local` 0.1.1 | MIT OR Apache-2.0 | below `ksni` |

`objc2`, `objc2-app-kit`, `objc2-core-foundation` and `windows-registry` are
named in `Cargo.toml` too, and were in the lock file before.

## Not tried yet

- Windows and Linux as a whole: they compile, and what they share with macOS is
  tested.
- That a click opens the menu, and how the icon looks in a light and a dark menu
  bar. The example makes the icon and changes it, and clicks on nothing.
