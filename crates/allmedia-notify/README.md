# allmedia-notify

Notifications of the system for downloads that finished or failed, and keeping
the computer awake while there is work. Not published.

```rust
const APP: App = App {
    name: "All Media Downloader",
    id: "io.github.1mrnewton.allmediadownloader",
};

let notifier = Notifier::start(System::new(APP).on_click(show_the_window));
notifier.event(Event::Window { in_front: false });
notifier.event(Event::Finished { name, size: Some(1_524_713_390) });

let awake = Awake::new(APP);
let guard = awake.hold("Downloading");
```

## Notifications

`Batches` decides, without a clock or a system: events and the time go in,
notifications come out. `Notifier` is the thread around it, and `System` shows.
A test puts a closure in the place of `System`.

**When.** Downloads that end close together are one notification. It comes once
three seconds have gone by without another (`QUIET`), or 30 seconds after the
first (`LONGEST`). None is shown while the window is in front, and what was
waiting when the window came to the front is dropped: it is on screen.

**What.**

| Downloads | Title | Body |
|---|---|---|
| One, finished | its name | `Finished · 1.42 GB`, or `Finished` if the size is not known |
| One, failed | its name | `Failed · ` and the reason |
| Several, finished | `5 downloads finished` | |
| Several, failed | `5 downloads failed` | |
| Both | `4 downloads finished` | `1 failed` |

Names and reasons may come from a server. Control characters, signs that nobody
sees and marks that turn the direction of the text go. Line breaks and runs of
blanks become one space, and letters without ink count as blanks. A name with
nothing left to show is `Unnamed download`. A title has at most 80 characters and
keeps the file's extension, a body has at most 200.

**Nobody waits.** `event` and `show` return at once. While the system hangs over
one notification (on macOS that can be until the user has answered a question),
what happens is counted in one batch, and at most four single ones wait. When a
notification could not be shown, the log says so once and
`Notifier::unavailable` gives the reason, also if the system's library panicked.
Nothing else fails, and the next one is tried as usual.

### The systems

| | macOS | Windows | Linux |
|---|---|---|---|
| Way | `UNUserNotificationCenter` | WinRT toasts | D-Bus, `org.freedesktop.Notifications` |
| Needs | An app bundle with a signature, ad hoc is enough | A Start menu shortcut with the app's id as `AppUserModelID` | A notification server |
| Name and icon | The bundle's | The shortcut's | `App::name`, the icon installed as `App::id` |
| Permission | macOS asks at the first notification | none | none |
| A click | macOS opens the app; `on_click` is not called | `on_click`, while the notification is on screen | `on_click`, where the server reports it |
| Markup in the body | not read | not read | escaped, unless the server says that it reads none |

- **macOS without a bundle** (`cargo run`, the command line tool): every
  notification is `Unavailable::NoBundle`, and the notification centre is not
  touched. It would end the program.
- **The main thread on macOS** has no part in sending: permission and request are
  waited for on the notifier's own thread. `Notification::show` of `notify-rust`
  is not used for it, because outside the main thread it sends nothing unless
  the main thread's run loop sleeps at that very moment. The run loop, which an
  app has, is needed for one thing: macOS asks there before it shows a
  notification of the program that is in front.
- **Why not the older `NSUserNotificationCenter`**, the default of
  `notify-rust`: it is deprecated since macOS 11, reports neither a refusal nor
  a missing permission, changes how the whole program reads its bundle
  identifier, and shows the notifications of a bare program as Finder's.
- **A click on macOS** is not heard of, because the library would have to ask
  the notification centre every half second whether the notification is still
  there. The app sees that it became active.
- **GNOME** takes the notifications of an app away when the connection closes that
  the first of them was sent over. The connections of the last 16 stay open for
  that, so in a long session some old ones can go early, and all go when the app
  ends. This is read from the source of GNOME Shell (`notificationDaemon.js`, on
  2026-12-26).

Compiled for all three. Nothing was shown on any of them yet: on macOS because
the first one asks the user a question, on Windows and Linux for want of a
machine.

## Awake

While a `Guard` lives the computer doesn't go to sleep by itself. The display
may turn off, and the user can still send the computer to sleep. Dropping the
guard or the end of the process, also a violent one, releases it. If the system
refuses, the log says so once and everything goes on.

| | How | To see it |
|---|---|---|
| macOS | `PreventUserIdleSystemSleep`; checked by `tests/awake.rs` | `pmset -g assertions` |
| Windows | `SetThreadExecutionState`, not run yet | `powercfg /requests`, as administrator |
| Linux | an `idle` lock of `logind`, not run yet | `systemd-inhibit --list` |

On Linux it depends on the desktop. `logind` keeps to the lock, but GNOME goes to
sleep by a timer of its own. From the source,
[that timer](https://github.com/GNOME/gnome-settings-daemon/blob/master/plugins/power/gsd-power-manager.c)
asks GNOME's session manager what is in its way, and
[the session manager](https://github.com/GNOME/gnome-session/blob/main/gnome-session/gsm-manager.c)
counts only what was reported to itself, not the locks of `logind` (both read on
2026-12-26). So GNOME may go to sleep all the same. To be tried on a real machine.

## Example

`cargo run -p allmedia-notify --example notify` shows one notification and keeps
the computer awake for a few seconds. On macOS make a bundle of it first, with
`crates/allmedia-notify/examples/bundle.sh`; it says how to start it. macOS then
asks whether "Notify Example" may show notifications.
