# allmedia-native-host

The small program that connects the browser extension to All Media Downloader.
The browser starts it and talks to it over stdin and stdout ("native
messaging"); it passes each request on to the running app through
[`allmedia-ipc`](../../crates/allmedia-ipc), and starts the app if it is not
running. It downloads nothing, opens no database and does not know the core.
Not published.

## Messages

Each message is a length of 32 bits in the machine's byte order, then that
many bytes of JSON in UTF-8.

From the extension; of a link only `url` is required, and `from` is optional in
the first three. Firefox's add-on never sends it:

```text
{"v":1,"id":7,"type":"ping","from":{"browser":"edge","version":"0.1.0"}}
{"v":1,"id":8,"type":"show","from":{"browser":"edge","version":"0.1.0"}}
{"v":1,"id":9,"type":"add","links":[{"url":"https://…","kind":"caught",
 "page_url":"https://…","page_title":"…","file_name":"…",
 "headers":[{"name":"Referer","value":"…"}]}],
 "from":{"browser":"edge","version":"0.1.0"}}
{"v":1,"id":10,"type":"cookies","site":"www.example.com","cookies":[{"name":"…",
 "value":"…","domain":".example.com","hostOnly":false,"path":"/","secure":true,
 "httpOnly":true,"session":false,"expirationDate":1999999999.5}],
 "from":{"browser":"edge","version":"0.1.0"}}
```

To the extension:

```text
{"id":9,"ok":true}
{"id":9,"ok":true,"left_out":[{"number":2,"message":"Magnet links can’t be downloaded yet."}]}
{"id":7,"ok":true,"running":true,"version":"0.1.0"}
{"id":9,"ok":false,"error":"refused","message":"The disk is full."}
```

`message` is for people. `error` is one of these:

| `error` | What happened | Did the app get it? |
|---|---|---|
| `not_running` | The app does not run and could not be started, or must not be for this message, was not ready after 15 seconds, hangs, or can't be reached | No |
| `refused` | The app said no; `message` has its reason | Yes, and did not take it |
| `bad_request` | Not a message of this contract, another `v`, or not one link within the limits of `allmedia-ipc`, or a cookie that breaks them | No |
| `version` | The running app is of a build that this one can't talk to, or that does not know this message | No |
| `unknown_outcome` | The request was sent and no answer came | Nobody knows. It is never sent again |

- `id` is a whole number. Every message with a readable one gets exactly one
  answer. A message without one gets a `bad_request` whose `id` is `null`.
- Messages are answered one after the other, in their order. A `ping` behind
  an `add` that starts the app waits for it. An extension that wants to know
  at once sends the ping with `sendNativeMessage`, which has a host of its own.
- Fields that are not known are ignored. An optional field may be `null`.
- `ping` never starts the app. If the app runs and can't be used, a ping gets
  a failure (`version`, `not_running`) and not `"running":true`.
- `cookies` hands over the login of one site, because the user has clicked for
  it. `site` is the host of the page, and a cookie has the fields of the
  browsers' `cookies` interface: those above are required but for
  `expirationDate`, and `partitionKey` goes on as well. All of them are taken or
  none. The app says yes once it asks the user whether to keep them; what the
  user says is not told. It never starts the app, and the sender has to be
  known: by its `from`, or because Firefox started this program. This program
  passes them on and keeps nothing.
- `add` and `show` start the app if it does not run and wait up to 15 seconds
  for it to listen. A running app has 15 seconds to answer.
- From the browser at most 1 MiB is taken (`allmedia_ipc::MAX_FRAME`). A
  longer message is refused before any memory is set aside, and passed over.
- Of the headers only `Referer`, `Origin`, `Cookie`, `Authorization`,
  `User-Agent`, `Accept` and `Accept-Language` go on to the app. The others
  are dropped without a word, and so is one of these that has no text for its
  `value`: the browser gives a header a `binaryValue` instead if it is not
  UTF-8. A list of headers can go in as the browser gives it.
- `kind` says how the extension came by a link: `caught`, `chosen` or
  `download`. The extension's README has what each means. Any other word, and
  anything that is no word, counts as no kind: then the app goes by what else
  it knows of the link, as it did before there were kinds.
- `from` says which browser the extension runs in (`chrome`, `edge`, `chromium`
  or `other`) and, if it likes, the extension's own version: digits and dots, at
  most 32 of them. The app keeps it with the time. One that is anything else is
  dropped whole, and never costs the message, but for that of cookies. It goes
  on with a ping as well, if the app runs.
- **Firefox is known by the arguments** and by nothing in a message, see
  [who starts it](#who-starts-it). Its add-on has no `from`, and this program
  adds `firefox` without a version. A `from` that says `firefox` in a program
  that Firefox did not start is dropped.
- `left_out` has the links that the app did not take while it took the others,
  each by its place in the message, the first being 1, and why. Sending the
  message again would add the others twice. An app that takes none of the links
  refuses the message instead.
- `page_title` and `file_name` only help, and never cost the link. In both,
  half of a surrogate pair (`"\ud83d"`, which JavaScript has where a script cut
  an emoji in two) becomes U+FFFD, and so does a NUL in a title and any control
  character in a name. One that is no text at all is dropped. A page title of
  more than 2 KiB is cut, and so is a file name of more than 1 KiB, which keeps
  its ending (`.zip`, `.tar.gz`).
- `url` and `page_url` have to be right. A half pair in one of them is a
  `bad_request`. A control character or more than 16 KiB in one leaves the link
  out, and so does a header that goes on and has a line break, a NUL or more
  than 32 KiB in its value. If no link is left, that is a `bad_request` too.

Stdout has nothing but these messages. Errors go to stderr, one line each,
without a link, title, header or cookie in them. The program ends with code 0 when
its input ends.

## Who starts it

| | Arguments | Messages |
|---|---|---|
| Firefox | The path of the manifest, and the id of the add-on | Taken from our add-on, `allmedia@1mrnewton.github.io`, as Firefox's. From any other id every message is a `bad_request` |
| Chrome, Edge and others made from Chromium | The origin of the extension, `chrome-extension://…`, on Windows also the handle of a window | The browser is the one in `from` |
| Anything else | | The same |

Which extensions may start this program is up to the browser, which goes by the
manifest. Nothing in a page or in a message changes the arguments. A program of
the same user can start this one with any it likes, and could talk to the app
without it just as well: see the README of `allmedia-ipc`.

## Where the app is

- Its data folder follows the same rule as in the app, `ALLMEDIA_DATA_DIR`
  first. The rule is written down twice: here in `src/paths.rs`, and in
  `apps/allmedia-desktop/src/paths.rs`. Change both together.
- Its program is `allmedia` (`allmedia.exe`) in the folder of this one, or
  `Contents/MacOS/allmedia` of the macOS bundle this one is in.
  `ALLMEDIA_APP` names another, for tests. In a debug build `ALLMEDIA_LIMIT_MS`
  says how long the app has for anything, in milliseconds, for tests too.
- The app is started without arguments, with its stdin, stdout and stderr
  connected to nothing, and in a process group of its own (on Windows outside
  of the browser's job, if the job allows it), because Firefox ends the group
  or job of a host. If two hosts start it at once, the app's own lock decides
  which one stays.

## Manifests

A browser finds the program by a manifest that lists the extensions that may
start it. The name in it is `app.allmedia.host`.

```text
allmedia-native-host manifest  --browser chrome --id <extension id>
allmedia-native-host install   --browser firefox --id <add-on id>
allmedia-native-host uninstall --browser firefox
```

`<browser>` is `chrome`, `edge`, `chromium` or `firefox`. `manifest` prints
the file, `install` writes it for the current user, and `uninstall` removes
it. A file in its place that does not name this host is somebody else's: both
leave it as it is and fail. For Firefox only the id above is of use: a manifest
for another one is written, and its messages are refused. `--host-path` is the program to start, if not this
one. `--root` replaces the home folder, and on Windows the registry too; tests
always use it. `uninstall` takes `--id` as well and does not look at it.

The exit code is 0 when that is done. It is 3 when an entry of another program
is in the way, whose path is then on stdout, and 1 for anything else. Both come
with a line on stderr that says why. The app's settings start the program with
these commands and go by that code.

| | macOS, under `~/Library/Application Support/` | Linux, under `~/` |
|---|---|---|
| Chrome | `Google/Chrome/NativeMessagingHosts/` | `.config/google-chrome/NativeMessagingHosts/` |
| Edge | `Microsoft Edge/NativeMessagingHosts/` | `.config/microsoft-edge/NativeMessagingHosts/` |
| Chromium | `Chromium/NativeMessagingHosts/` | `.config/chromium/NativeMessagingHosts/` |
| Firefox | `Mozilla/NativeMessagingHosts/` | `.mozilla/native-messaging-hosts/` |

A browser whose profile was moved (`--user-data-dir`, or `XDG_CONFIG_HOME` on
Linux) may look elsewhere.

On Windows the manifest can be anywhere, and the browser finds it by the
default value of a key of the user, under `HKEY_CURRENT_USER\SOFTWARE\`:

| | Key |
|---|---|
| Chrome | `Google\Chrome\NativeMessagingHosts\app.allmedia.host` |
| Edge | `Microsoft\Edge\NativeMessagingHosts\app.allmedia.host` |
| Chromium | `Chromium\NativeMessagingHosts\app.allmedia.host` |
| Firefox | `Mozilla\NativeMessagingHosts\app.allmedia.host` |

- `install` writes the manifest to
  `AllMediaDownloader\NativeMessagingHosts\<Browser>\app.allmedia.host.json` in
  the user's local app data (`%LOCALAPPDATA%`), and its path to the key.
- A key that leads to any other file is somebody else's. `install` and
  `uninstall` leave it as it is and fail with an error that names it. So they
  do with a file of somebody else in the place of the manifest.
- `uninstall` removes the file, the key, and of the folders above the file
  those that are empty then. The keys above its own stay.
- With `--root <folder>` the file `<folder>\HKEY_CURRENT_USER\SOFTWARE\…` stands
  in for a key and has its value in it, and `<folder>\AppData\Local` is the
  local app data.
- The path of this program is written without the `\\?\` in front that Windows
  sometimes gives it, because other programs read it.

## Sources

Read on 2026-12-25, and the arguments of Firefox again on 2027-01-01:

- Framing, 1 MB at most to the browser, the arguments (the extension's origin,
  on Windows also `--parent-window`), the manifest and its places for Chrome
  and Chromium:
  <https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging>
- The same for Firefox, whose arguments are the path of the manifest and the
  id of the add-on, and how it ends a host:
  <https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_messaging>
- Manifest and places for Firefox:
  <https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_manifests>
- Places for Edge:
  <https://learn.microsoft.com/en-us/microsoft-edge/extensions/developer-guide/native-messaging>

## What was not checked

- No browser has started this program yet. The tests play the browser.
- It has only been run on macOS. For Windows and Linux it is compiled and has
  never been run.
- On Linux: the places of the manifests, and browsers in a sandbox (Snap,
  Flatpak).
- On Windows: `install` and `uninstall` with the real registry. The rest of
  them is tested with the stand-in of `--root`, on macOS.
- On Windows: that the pipes carry the bytes unchanged, that the app outlives
  the browser's job, and that `ALLMEDIA_APP` may be a `.cmd` file as the tests
  have it. The app may also inherit the browser's pipe handles there: the
  standard library has no stable way to prevent it. It would not write to
  them, but the browser could take the host for alive until the app quits.
- On macOS: whether the system counts an app that was started this way as the
  browser's when it asks for access to a folder.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
