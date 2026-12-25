# Browser extension

Hands the browser's downloads and the videos on a page to All Media Downloader.
For Chrome, Edge and Firefox; Manifest V3. Plain JavaScript, HTML and CSS: a
browser loads this folder as it is, with no build step, no packages and no
code from elsewhere.

**Nothing here has been tested in a browser yet.** The logic is tested with a
stand-in for the browser's interface (`tests/browser.js`) and one for a page
(`tests/dom.js`). What a real browser does is described below from its
documentation, and has to be checked by hand.

## What it does

- **Takes over downloads**, once switched on in the popup. The link goes to the
  app first; the browser's download is cancelled only after the app said yes.
  On every other outcome it goes on in the browser untouched.
- **Menu** "Download with All Media Downloader" on links, images, video and
  audio.
- **Catches videos**: media files, HLS and DASH manifests, and `<video>` and
  `<audio>` with a direct address; one entry per video. The number on the
  toolbar icon counts them, the popup lists them, and a button appears on the
  player.
- **Leaves DRM alone.** Where a page uses encrypted media, or on a few known
  services, the button says so and nothing is sent. Links to such a video are
  refused as well, and before anything is sent the page's players are looked
  at once more. Keys and licence requests
  are never looked at.
- **Off** per site or everywhere, in the popup.

Quality is chosen in the app, never here. Which site a page belongs to is also
the app's business: it gets the link of the page and the caught link.

## Permissions

| Permission | Why |
|---|---|
| `nativeMessaging` | Talks to the app through the native host `app.allmedia.host` |
| `downloads` | Sees a new download and cancels it once the app has it |
| `contextMenus` | The entry in the context menu |
| `webRequest` | Sees which media files and manifests a page loads, and the headers they were asked for with. Only looks: it changes and blocks nothing |
| `webNavigation` | Clears a tab's list when the tab goes to another page |
| `storage` | The switches of the popup, and the tabs' lists while the browser runs |
| `http://*/*` | Videos can be on any site. Also gives the title and address of the tab |
| `https://*/*` | The same |

## What is kept, and what is sent

- Headers of requests are held in memory only, never in storage and never in a
  log. When the browser stops the background script they are gone.
- `Referer`, `Origin` and `User-Agent` go along with a link. `Cookie` and
  `Authorization` go along only for a video the user has clicked, and only
  those of that very request.
- The lists of the tabs, and the links that were sent without an answer, are in
  `storage.session`, which is not written to disk.
  Only the switches are in `storage.local`.
- Everything goes to the app on this computer and nowhere else.
- In a private window the extension does nothing unless the user has allowed it
  there in the browser's own settings.

## Messages

To `app.allmedia.host`, each to a host process of its own:

```text
{"v":1,"id":7,"type":"ping"}
{"v":1,"id":8,"type":"show"}
{"v":1,"id":9,"type":"add","links":[{"url":"https://…","page_url":"https://…",
 "page_title":"…","file_name":"…","headers":[{"name":"Referer","value":"…"}]}]}
```

Back come `{"id":9,"ok":true}`, for a ping also `running` and `version`, or
`{"id":9,"ok":false,"error":"…","message":"…"}` with `not_running`, `refused`,
`bad_request`, `version` or `unknown_outcome`. A browser that could not start
the host counts as `not_running`; a host that ends without an answer counts as
`unknown_outcome`. After that the link is not sent again until the browser is
closed, not by a click, the menu or a download, because the app may have it.
A download of that link stays in the browser.

## The files

| | |
|---|---|
| `manifest.json` | Chrome and Edge |
| `manifest.firefox.json` | What differs in Firefox: laid over `manifest.json`, key by key; `null` removes a key |
| `background.js`, `lib/` | The background script. `lib/extension.js` joins the browser's events to the rest; `lib/media.js` and `lib/tab.js` decide what is an entry |
| `content.js`, `content/` | The script in pages, and the button. Content scripts can't be modules, so these share one object, `AllMedia` |
| `popup.*` | The popup |
| `theme.css`, `content/theme.js` | The app's colours and sizes. Made from `theme.rs` by `bun run theme`; a test fails when they are out of date |
| `icons/` | The mark. After a change to an SVG: `for s in 16 32 48 128; do rsvg-convert -w $s -h $s icons/mark.svg -o icons/mark-$s.png; done`, and 16 and 32 for `mark-light` and `mark-dark` |

```text
bun test           # all tests
bun run firefox    # writes the Firefox add-on to target/browser-firefox
```

## Checking by hand

First the app and its native host, from the repository's folder:

```text
cargo build -p allmedia-desktop -p allmedia-native-host
```

### Chrome and Edge

1. Open `chrome://extensions` (`edge://extensions`), switch on "Developer
   mode", choose "Load unpacked" and pick this folder, `extensions/browser`.
   After a change to its files, reload it on its card.
2. Copy the id shown on its card, 32 letters, and let it start the host:
   `target/debug/allmedia-native-host install --browser chrome --id <id>`
   (`--browser edge` for Edge). The id belongs to the folder's path: after
   moving the folder, do this again.

### Firefox (128 or newer)

1. `bun run firefox` in this folder.
2. Open `about:debugging#/runtime/this-firefox`, choose "Load Temporary
   Add-on" and pick `target/browser-firefox/manifest.json`. It is gone when
   Firefox is closed.
3. `target/debug/allmedia-native-host install --browser firefox --id allmedia@1mrnewton.github.io`
4. If nothing is caught, look in `about:addons`, Permissions: access to all
   websites can be taken away there.

### Then, in each browser

Reload pages that were open before.

1. The popup says "Connected" while the app runs, and "Not running" otherwise.
   "Open All Media Downloader" starts it.
2. A page with an MP4 in a `<video>`: the button appears in the player's corner
   while the pointer moves over it, goes after two seconds, and a click brings
   the video to the app. The icon shows 1.
3. A page with an HLS stream (hls.js has a demo page): one entry, "Stream", and
   still one after a change of quality.
4. A YouTube video: one entry. The app gets the link of the page.
5. An encrypted stream (the Shaka Player demo has some marked Widevine): the
   button says "DRM-protected, can’t be downloaded", the popup shows the tag,
   and nothing reaches the app. The same after going to another page and back,
   and after a change to another encrypted video of the page. If you know a
   site whose player is in a shadow root, try an encrypted video there, too.
6. The menu on a link, an image and a video.
7. "Take over downloads from the browser" on, then download a large file: it
   appears in the app and is cancelled in the browser. Quit the app, take its
   native host away (`uninstall`), and try again: the browser finishes it.
8. Both switches for catching videos: no button, no number, no list.
9. Leave the browser alone for a minute with a caught video, so that it stops
   the background script (`chrome://extensions` then says "inactive"), and
   open the popup: the video is still listed.
10. A private window: nothing happens there until it is allowed.

Worth a closer look, because the documentation leaves it open:

- a video page that Chrome loads ahead of the click (its "Preload pages"
  setting), and going back to a protected video: Chrome documents a second
  `onCommitted` for both, and here only stand-ins sent it;
- whether `Authorization` is in what Chrome shows. Its page says that
  `onBeforeSendHeaders` does not get it, and nothing about `onSendHeaders`,
  which is used here;
- whether an MP4 opened in a tab of its own shows the button;
- whether a small file is finished before the app has answered. Then both have
  it;
- how the badge and the grey icon look on the browser's own themes.

## Known limits

- A download that needs a sign-in may fail in the app after it was taken over:
  a taken-over download goes without cookies, because nobody clicked for the
  app. It stays in the browser's list as cancelled and can be retried there.
  Answers to a form and sign-ins by header are left to the browser.
- After a protected video a page that only changes its address stays protected
  while its player keeps the keys, even if the next video is free. Loading the
  page anew clears that.
- Playlists are not read, only watched. Which one belongs to which master goes
  by place, name and time (`belongsTo` and `isLike` in `lib/media.js`; the
  layouts that are known to work are in `tests/layouts.test.js`):
  - Where place and name don't tell, the first quality has to follow its master
    within ten seconds. A page that loads the master and lets the player start
    much later then shows two videos, and the button sends the second. Once
    one quality is known, the others belong to it at any time.
  - A site that keeps the qualities of a video in quite another folder of the
    same server shows one video more than once. The button still sends the
    master, if the first quality came within ten seconds and the playlists
    have sizes or bitrates in their names or folders.
  - A quality with an unusual name shows as a second video, and the button
    sends it, when it comes more than ten seconds after the master: in
    `/v/720p/index.m3u8` and `/v/trailer/index.m3u8` nothing tells whether the
    second is a quality or another video. The same goes for a language or a
    bare number that comes so late after a size, as `en.m3u8` or `1.m3u8` after
    `720p.m3u8`. Known are sizes, bitrates and the usual words, such as
    "source", "original", "auto" and "ultra" (`QUALITY` and `LEVEL` in
    `lib/media.js`), and numbers where the known quality has one, too.
  - A sound track or subtitles beside the master, such as `en.m3u8`, can show
    as an entry of their own. The button still sends the master. Not where the
    track has an unusual name, as `english.m3u8` has, and the qualities lie in
    folders below it: then the button sends the track.
  - Two videos can count as one where their playlists lie beside a playlist
    called "master", where they come from two servers within ten seconds, or
    where the second one loads no master and its playlist lies where another
    quality of the first would: below the same folder, or beside a known one
    with only another number or token. Not where the qualities are called like
    their master, as `film1_720p.m3u8` is beside `film1.m3u8`: then
    `film2_720p.m3u8` is another video, and so is `film-2_720p.m3u8` beside
    `film-1.m3u8`.
  - `film-2.m3u8` may be the next video after `film.m3u8`, or its second
    quality. Within ten seconds it counts as a quality, unless a playlist with
    a size, such as `film_720p.m3u8`, was seen before: then it is a video.
    `film-2_720p.m3u8` without such a playlist and without a master of its own
    counts as a quality at any time.
  - When a player goes to a second video within ten seconds, and names don't
    tell that it is one, the button sends the first until a quality of the
    second was seen. If these videos have no masters, it sends the first until
    one more comes later or the page is loaded anew. The popup lists all of them.
- A tag that plays a manifest fetches the segments itself. Those in another
  place than the playlists are known by their number, so the first two are
  listed until the third comes. And where such a page has three or more files
  in one folder that no player names, they are taken for segments.
- Playlists of one path that differ only in the query count as one, because
  players ask for the same one with an ever new query. Files are told apart by
  the query; the parameters that sign a link don't count, and neither does any
  other difference between two addresses of one path and one size.
- A page that changes only its address while a stream plays on, and asks for no
  playlist again, stands for the stream itself: the app gets the page's link.
- Nothing tells which player a stream was fetched for. Where a page has several
  players fed by scripts, they have no button once a stream was caught; the
  popup lists the streams.
- A script that feeds a player without a manifest stands for its page: the app
  gets the page's link and has to find the video there.
- In Chrome and Edge a player in a *closed* shadow root of an ordinary element
  such as a `<div>` has no button at first: asking for the roots of all
  elements is too much work while a page runs, so it is done only when
  something is about to be sent. A protected player is found then, and nothing
  is sent. Those of the page's own elements, `<my-player>`, are always found,
  and Firefox shows all of them.
- **DRM can go unnoticed** where the page's script can't see the player: one
  that was never put into the document. Its stream is listed in the popup and
  can be sent, unless the site is one of the known services. The app then
  checks the manifest for protection itself.
- There is no button over a video that fills the screen. The popup lists it.
- The button on a player comes only with the pointer. The popup has the same
  videos for the keyboard.

## Sources

Read on 2026-12-25.

- Chrome: [webRequest](https://developer.chrome.com/docs/extensions/reference/api/webRequest),
  [downloads](https://developer.chrome.com/docs/extensions/reference/api/downloads),
  [storage](https://developer.chrome.com/docs/extensions/reference/api/storage),
  [contextMenus](https://developer.chrome.com/docs/extensions/reference/api/contextMenus),
  [webNavigation](https://developer.chrome.com/docs/extensions/reference/api/webNavigation),
  [native messaging](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging),
  [loading an unpacked extension](https://developer.chrome.com/docs/extensions/get-started/tutorial/hello-world),
  [the life of a service worker](https://developer.chrome.com/docs/extensions/develop/concepts/service-workers/lifecycle),
  [content scripts](https://developer.chrome.com/docs/extensions/reference/manifest/content-scripts),
  [dom](https://developer.chrome.com/docs/extensions/reference/api/dom),
  [pages loaded ahead or kept in the cache](https://developer.chrome.com/blog/extension-instantnav),
  [prerendering](https://developer.chrome.com/docs/web-platform/prerender-pages)
- Microsoft: [loading an extension in Edge](https://learn.microsoft.com/en-us/microsoft-edge/extensions/getting-started/extension-sideloading).
- Mozilla: [loading a temporary add-on](https://extensionworkshop.com/documentation/develop/temporary-installation-in-firefox/).
- MDN: [webRequest](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/webRequest),
  [onSendHeaders](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/webRequest/onSendHeaders),
  [DownloadItem](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/downloads/DownloadItem),
  [getAllFrames](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/webNavigation/getAllFrames),
  [openOrClosedShadowRoot](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/dom/openOrClosedShadowRoot),
  [attachShadow](https://developer.mozilla.org/en-US/docs/Web/API/Element/attachShadow),
  [background scripts](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Background_scripts),
  the manifest keys [background](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/manifest.json/background),
  [action](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/manifest.json/action),
  [host_permissions](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/manifest.json/host_permissions) and
  [browser_specific_settings](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/manifest.json/browser_specific_settings),
  [differences to Chrome](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Chrome_incompatibilities)
- The oldest versions, 112 and 128, from
  [MDN's compatibility data](https://github.com/mdn/browser-compat-data/tree/main/webextensions):
  Chrome 112 has ten megabytes for `storage.session`; Firefox 127 began to ask
  for access to websites when an add-on is installed, and 128 is the first
  long-term release after that.
- Mozilla on [data that leaves an add-on](https://extensionworkshop.com/documentation/develop/firefox-builtin-data-consent/).
  It does not say whether a program on the same computer counts as outside.
  The manifest takes the strict reading and names what the app may get; look
  at it again before the add-on is signed.

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
