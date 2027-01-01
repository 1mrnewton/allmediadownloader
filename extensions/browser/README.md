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
  app first; the browser's download is cancelled only after the app has taken
  it. On every other outcome it goes on in the browser untouched.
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
- **Hands over the login of a site** when the user clicks "Send this site's
  login to the app" in the popup, for posts that only a member can see. The app
  then asks whether to keep it; until the user says Import there, nothing is
  saved. See [The login of a site](#the-login-of-a-site).
- **Does nothing by itself in a private window.** No download is taken over
  there and no login handed over. Only a click on a video or in the menu sends
  something.
- **Off** per site or everywhere, in the popup.
- **Says so where the click was** if the app did not take a link: "Not added: "
  and the app's reason, in the button's place or in the row of the popup.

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
| `cookies` (optional) | The login of a site, when the user hands it over. Not there after the installation: it is asked for at the first click on that button |

## What is kept, and what is sent

- Headers of requests are held in memory only, never in storage and never in a
  log. When the browser stops the background script they are gone.
- `Referer`, `Origin` and `User-Agent` go along with a link. `Cookie` and
  `Authorization` go along only for a video the user has clicked, and only
  those of that very request.
- The cookies of a site are read at the click on its button, sent, and
  forgotten. They are never in storage, in a log or on the screen, and neither
  are their names.
- The lists of the tabs, and the links that were sent without an answer, are in
  `storage.session`, which is not written to disk.
  Only the switches are in `storage.local`.
- In Chrome, Edge and their like every message says which browser this is and
  which version of the extension, so that the app can show what it is connected
  to. **In Firefox no message says either**: the native host knows that Firefox
  started it for this add-on, and the app does without the version. Of what the
  browser says about itself only the `User-Agent` above goes along, as one of
  the headers by which a site gives out its file.
- Everything goes to the app on this computer and nowhere else.
- In a private window the extension does nothing unless the user has allowed it
  there in the browser's own settings. Then it still does nothing by itself: it
  lists videos in the popup and puts the button on players, and only a click on
  one of them or in the menu sends something, and that alone. Downloads are
  left to the browser, and the popup has no button for the login. It is the
  same in Chrome, Edge and Firefox.

## The login of a site

One click hands over the cookies of the site in the current tab, once. There is
no list of sites, nothing is sent again later, and another site needs another
click.

- **Not everywhere.** On the film and TV services that protect all they play
  (`PROTECTED_HOSTS` in `lib/hosts.js`) there is no such button, and the
  background script refuses the message. Nothing can be downloaded there, so a
  login would be handed over for nothing. Nor is there one in a private window,
  and a message from there is refused as well: the app would keep what belongs
  to a window that leaves nothing behind.
- **Which cookies.** Those that the browser would send to this page's address.
  That includes the ones a parent of the host has set for all hosts below it:
  `.example.com` for a page of `www.example.com`. With them go the other
  cookies of the page's own host, those for other paths, and those of the hosts
  below it. What belongs to another host below the same parent never goes
  along: nothing of `api.example.com` from `www.example.com`, and nothing of
  `b.github.io` from `a.github.io`. Cookies that a site keeps in a part of its
  own (`Partitioned`) come along where the browser can name the part of a tab:
  Chrome and Edge since 132.
- **Where a site ends** the extension does not know: it has no list of the
  public suffixes, below which everybody can have a site of their own. Names
  are all it goes by. See the [known limits](#known-limits).
- **From which window.** From the tab's own cookie store, so a container of
  Firefox gives its own and no others, and the cookies of a private window
  never go along with those of another one.
- **The way.** To the native host, which looks at the form and passes them on,
  and from there to the running app. The app is not started for it. It answers
  as soon as it asks the user, and that question is in the app. At most 400
  cookies go in one message, of at most 4 KiB each (name and value) and
  900,000 bytes together. More, or a line break in one, and nothing is sent.
- **The permission.** `cookies` is optional in both manifests and asked for in
  the click. Firefox grants it without a question, by its documentation, and
  Chrome's list of permissions names no warning for it, so there may be no
  question there either. The line below the button, which names the site and
  where its cookies go, is there for that reason. A browser keeps a permission
  that was granted; it changes nothing about the click that each site needs. If
  it is refused, the popup says that nothing was sent, and asks again only when
  the button is clicked again.
- **What it protects against, and what not.** A page can't ask for it: only the
  popup is heard. The app takes such a message from this extension's native host
  only, not from a second start of the app or another tool that talks to it, and
  saves nothing without the user. But the app goes by what the message says of
  itself. A program that runs as the same user could say the same, and make the
  app ask about cookies of its own. It would gain nothing by it, and such a
  program can read the browser's files anyway. Nothing here can prevent that.

## Messages

To `app.allmedia.host`, each to a host process of its own:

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

The cookies have the fields of the browser's own `cookies` interface, and
`partitionKey` where there is one. `kind` says how the extension came by a link, because the app can't see it from
the link:

| `kind` | What it is | What the app does |
|---|---|---|
| `caught` | A video that a player on the page was seen to load: from the button, from the popup, and from the menu on that player | Asks the site's extractor about the page first, if it has one for it, and takes the link if the page has nothing |
| `chosen` | What the menu was opened on: a link, an image, or a video that was not caught | Downloads this link, whatever the page is |
| `download` | A download that the browser had begun | The same |

Without a `kind`, as from the first builds of this extension, the app takes a
link with a page and no page title for a `download` and every other one for
`caught`.

`from` is the browser (`chrome`, `edge`, `chromium`, or `other` for any other,
such as Brave or Opera) and the version in this extension's manifest. In Firefox
there is no `from`: the host adds it, without a version, because Firefox names
the add-on when it starts the host. It does so for the id in
`manifest.firefox.json` only, and refuses every other add-on. The app
keeps when it last heard from each. So that it does, the extension sends a
ping when the browser starts, when it was installed or updated, when it was
switched on again (Chrome says so since version 155), and when the popup opens,
and never by a timer. A ping does not start the app, so an app
that was closed then hears of the browser with the next message.

Back come `{"id":9,"ok":true}`, for a ping also `running` and `version`, or
`{"id":9,"ok":false,"error":"…","message":"…"}` with `not_running`, `refused`,
`bad_request`, `version` or `unknown_outcome`. If the app took only some of
several links, the yes has `"left_out":[{"number":2,"message":"…"}]`: which
ones it did not take, the first being 1, and why. A download that was left out
stays in the browser. A host that is older than this says yes and no more.
A browser that could not start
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
| `tools/messages.js` | Writes the messages that the tests of the native host and of the app begin with, by `bun run messages`; a test fails when they are out of date |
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

The app says how to do the rest: Settings, Browser, "Set up…" beside the
browser. It shows this folder and puts the host's manifest in place. For
Firefox do step 1 below first, because this folder is not the add-on for it.
The line says "Connected" once the browser was heard, for which the popup has
to be opened once.

With `ALLMEDIA_BROWSER_ROOT` set to a folder, the app looks for browsers in
there and writes manifests below it, and leaves the real ones alone. That is
for trying the settings, and no browser reads what they write.

The same without the app's help:

### Chrome and Edge

1. Open `chrome://extensions` (`edge://extensions`), switch on "Developer
   mode", choose "Load unpacked" and pick this folder, `extensions/browser`.
   After a change to its files, reload it on its card.
2. Copy the id shown on its card, 32 letters, and let it start the host:
   `target/debug/allmedia-native-host install --browser chrome --id <id>`
   (`--browser edge` for Edge). The id belongs to the folder's path: after
   moving the folder, do this again.

### Firefox (140 or newer)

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
   "Open All Media Downloader" starts it. After that the file `browsers` in the
   app's data folder has a line for this browser.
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
10. A private window: nothing happens there until it is allowed. Allow it, and
    with "Take over downloads from the browser" on download a file there: it
    stays in the browser. The popup has no "Send this site's login to the app".
    A caught video and the menu still bring their link to the app.
11. "Send this site's login to the app", on a site where you are signed in with
    an account for tests. See whether the browser asks for the permission, and
    whether the first click then goes through or the popup closes. The app comes
    forward and asks; Cancel, and Settings, Cookies lists nothing. Click once
    more while the app still asks: the popup says to finish that first. Import,
    and a post that needs the login downloads. The same with the app closed: the
    popup says that it isn't running.
12. Firefox only: its line in the app's settings says "Connected", though no
    message names it, and the line in the file `browsers` has a `-` where the
    others have a version.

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

## For the maintainer: signing

**Not tried.** These steps are from Mozilla's documentation, read on
2027-01-01, and nobody has gone through them for this add-on. They need an
account, so only the owner can take them. Nothing in this repository signs or
uploads anything.

Firefox installs only add-ons that
[Mozilla has signed](https://extensionworkshop.com/documentation/publish/signing-and-distribution-overview/),
also those that are in no store. That is "self-distribution", or unlisted:
Mozilla checks and signs the file, and it can't be found or installed on
addons.mozilla.org.

**What Mozilla asks.** [Its policies](https://extensionworkshop.com/documentation/publish/add-on-policies/)
hold for unlisted add-ons too, and for what goes to a program on the same
computer. Two of them decided how the add-on behaves:

- Technical data has to be optional: the user may decline it, and everything
  has to work without it. The add-on sends neither the name of the browser nor
  its own version, so its manifest names no `technicalAndInteraction`, and
  there is nothing to decline.
- "Data from private browsing sessions must not be stored." From a private
  window nothing is sent by itself and never a login. What a click there sends
  is one link, with the headers it was loaded with, because the user wants that
  very file kept.

Whether Mozilla sees it the same way shows only when it looks at the add-on.

**The files.** From the repository's folder, with everything committed:

```text
(cd extensions/browser && bun test)
python3 packaging/test_extension.py
python3 packaging/extension.py --zip target/signing
git archive --format=zip -o target/signing/sources.zip HEAD Cargo.toml packaging/extension.py extensions/browser apps/allmedia-desktop/src/theme.rs
```

`allmedia-firefox-VERSION.zip` is the one to sign. `allmedia-chromium-VERSION.zip`
is for Chrome and Edge and has no place at Mozilla.

**The steps**, by
[Submitting an add-on](https://extensionworkshop.com/documentation/publish/submitting-an-add-on/):

1. On [addons.mozilla.org](https://addons.mozilla.org/) click "Log in" with a
   Mozilla account, or "Register".
2. In the [Developer Hub](https://addons.mozilla.org/developers/) click "Submit
   Your First Add-on" or "Submit a New Add-on". Choose **"On your own"**, not
   "On this site", and "Continue".
3. "Select a file": `allmedia-firefox-VERSION.zip`. The validator looks at it.
   After an error it does not go on. Warnings don't stop it, but Mozilla advises
   to see to them.
4. Select the platforms: Firefox for the desktop only. The app that the add-on
   belongs to does not run on Android. "Continue".
5. The question about source code: "Yes", and "Browse" to `sources.zip`. Two
   files of the add-on, `theme.css` and `content/theme.js`, are written by a
   tool, and [Mozilla asks for the sources](https://extensionworkshop.com/documentation/publish/source-code-submission/)
   of such files, with every version. How to build it is
   [below](#building-the-add-on-for-firefox). "Continue".
6. "Go to My Submissions", and wait for the e-mail that says it is signed.
7. Follow the link in it, or in My Add-ons open the add-on and click "View All"
   under the latest version. Select the version, right-click the link of the
   file and "Save Link As…". That is the signed copy.
8. Try it: in Firefox, "Add-ons and themes", the cog, "Install Add-on From
   File", as in
   [Installing a self-distributed add-on](https://extensionworkshop.com/documentation/publish/install-self-distributed/).
   Then go through [the list above](#then-in-each-browser), points 10 to 12 with
   care: they are what was changed for Mozilla's policies.

Mozilla may look at it again at any time later. The manifest has no
`update_url`, so Firefox looks for a
[newer version](https://extensionworkshop.com/documentation/publish/self-distribution/)
only among the listed add-ons and finds none: users have to install each new
one themselves.

### Building the add-on for Firefox

For a reviewer who has the sources: it was made on macOS with Python 3.9 and
[Bun 1.4.0](https://bun.com/docs/installation), and needs no packages. In the
folder of the sources:

```text
bun extensions/browser/tools/theme.js
python3 packaging/extension.py --zip dist
```

The first line writes `theme.css` and `content/theme.js` from the app's
`theme.rs`. They are there already, and it changes nothing in them. All other
files are as they were written, except for `manifest.json`, which is
`manifest.json` with `manifest.firefox.json` laid over it. The second line
writes `dist/allmedia-firefox-VERSION.zip`, the same to the byte as the one
that was uploaded.

## Known limits

- A download that needs a sign-in may fail in the app after it was taken over:
  a taken-over download goes without cookies, because nobody clicked for the
  app. It stays in the browser's list as cancelled and can be retried there.
  Answers to a form and sign-ins by header are left to the browser.
- After a protected video a page that only changes its address stays protected
  while its player keeps the keys, even if the next video is free. Loading the
  page anew clears that.
- The login of a site whose pages are on one host and whose files on another
  one beside it, `www.example.com` and `api.example.com`, lacks the cookies that
  belong to the second host alone. Firefox gives no `Partitioned` cookies, and
  none at all where its setting for "first-party isolation" is on.
- On a page of a public suffix itself, such as `github.io`, the cookies of the
  sites below it go along, and those belong to strangers. Few such hosts have a
  page. The app still asks before it keeps anything.
- "Catch videos on example.com", switched off in a private window, is remembered
  for that site like in any other window: its name is then in `storage.local`.
- Playlists are not read, only watched, so which one belongs to which master is
  a guess from place, name and time. The layouts where the guess fails are
  [listed below](#layouts-that-are-not-told-apart).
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

## Layouts that are not told apart

Which playlist belongs to which master goes by place, name and time (`belongsTo`
and `isLike` in `lib/media.js`). The layouts that work are the tables in
`tests/layouts.test.js`. These are the ones that don't, all of them, and
`tests/limits.test.js` holds each to what is said here. The addresses are
without their `.m3u8`, "late" is more than ten seconds after the one before, and
`//edge` is a second server.

One video is listed more than once:

1. The first quality comes late, and nothing says surely that it is one:
   `/v/film`, late `/v/a/index`. So late it is known only by a size or a word
   in `QUALITY` or `TRACK`, by a bitrate behind the master's name in the same
   folder, by lying in a folder of that name beside the master, or by that very
   name in a folder called like a size, a bitrate or a language, or by a folder
   like `rendition_0`. Not by a mere number, as in `/v/film`, late `/v/film_1`,
   or `/v/film-1`, late `/v/film-1_0` or `/v/1/film-1`; not by a folder of the
   name elsewhere, as in `/v/film-1`, late `/v/hls/film-1/2500/index`; and not
   where the name itself is a number: `/v/7`, late `/v/2500/7`. On a second
   server names never tell for that long: `/v/film`, late `//edge/x/film_720p`.
   The button sends the quality. The same happens to the second of two videos
   whose masters are loaded at once, if it starts late: `/v/video-1`,
   `/v/cats`, `/v/hls/video-1_2500`, `/v/hls/video-1_5000`, late
   `/v/hls/cats_2500`, `/v/hls/cats_5000`. The first video is one entry and the
   second is three, and the button sends the last. Once one quality is known,
   the others belong to its master at any time.
2. The qualities lie in quite another folder of the same server: `/lists/42`,
   `/hls/42/720p`, `/hls/42/1080p`. The button sends the master if the first
   quality is not late and they have sizes or bitrates in their names or
   folders. With `/hls/42/1` and late `/hls/42/2` it sends the last.
3. The master lies in the server's root, and playlists of its own name in
   folders that name no size: `/film`, `/2500/film`, `/5000/film`. The button
   sends the last. So it is with folders of its name and no size below them:
   `/film`, `/hls/film/1`, late `/hls/film/2`. If all come soon, the button
   sends the master.
4. The same with folders on a second server: `/v/film`, `//edge/2500/film`, and
   `/v/index`, `//edge/0/index`. The button sends the last.
5. The qualities lie beside the master and name neither it nor a size: `/v/film`,
   `/v/0`, `/v/1`, or a language, a number or an id. The button sends the
   master, but a late one of them is sent itself.
6. A quality with an unusual name comes late after one with a usual name:
   `/v/film`, `/v/720p/index`, late `/v/trailer/index`. It may as well be
   another video, so the button sends it. The same goes for a language or a bare
   number: `/v/film`, `/v/720p`, late `/v/en`. Known are sizes, bitrates and the
   words in `QUALITY` and `LEVEL`, and numbers where the known quality has one.
7. A sound track beside the master has an unusual name, and the qualities lie in
   folders below it: `/v/film`, `/v/english`, `/v/720p/index`. The button sends
   the track.
8. All playlists are called "master" or "manifest", in folders that name no
   size: `/v/master`, `/v/2500/master`, `/v/5000/master`. The button sends the
   last.
9. The video is called like a track. `/v/video-1` is known as a video only by
   its name in other names or by folders below it, not with `/v/720p` beside it
   or `//edge/720p/index` elsewhere, nor with a word that nobody knows, as in
   `/v/english/video-1`: then the button sends the quality. `/v/audio-1` is
   never known as one on a second server: `//edge/audio-1/720p` is sent. With
   `/v/track-1`, `/v/720p/index`, `/v/track-2/index` the last one is listed as
   the next video. And of `/v/video1`, `/v/hls/video1`, late `/v/hls/video2` the
   last one is sent. So it is with the tracks of `/v/track-1` where more than
   the count is in their path: `/v/1/track-1`, `/v/1/track-2`, or
   `/v/track-1/track-1`, `/v/track-2/track-2`, or `//edge/x/track-1/index`, late
   `//edge/x/track-2/index`. Of `/v/track-1-master`, `/v/1/track-1`,
   `/v/1/track-2` the master is sent, but the last one is listed as well. The
   same goes for "quality", "rendition", "layer" and the like, for `/v/video1`,
   `/v/1/video1`, `/v/1/video2`, and for `/v/video2`, `/v/1/video1`,
   `/v/1/audio1`, where `/v/1/video1` is sent.
   A folder with a word that nobody knows makes another video of such a name if
   the path has nothing else, or only a size, a number of one or two digits or a
   word such as "audio" or "index" behind the name, or a bitrate or a short word
   before it: `/v/track-1`, `/v/streams/track-1`, or `/v/streams/track-1/720p`,
   `/v/streams/track-1/10`, `/v/streams/track-1/audio`, or
   `/v/streams/lo/track-1`, `/v/streams/hi/track-1`. With
   `/v/streams/track-1/128` or `/v/streams/720p/track-1` it is one video.
10. A number may count the qualities or the videos. `/hls/10` beside `/hls/1234`
    is taken for the next video, and only one digit for a quality. `/v/film_2`
    after `/v/film` and `/v/film_2500` is taken for the next film.
11. The page never loads a master: `/hls/720p`, `/hls/1080p`. The button sends
    the last.

Two videos are listed as one, and the button sends the first:

12. The second lies beside a playlist with a name that says nothing, such as
    "master" or "stream": `/v/master`, late `/v/film`, and `/v/stream`,
    `/v/film`.
13. They come from two servers within ten seconds: `/v/cats`, `//edge/x/dogs`.
14. The second loads no master, and its playlist lies where one more quality of
    the first would: `/v/film`, `/v/720p/index`, late `/v/1080p/index`. Within
    ten seconds any folder below the first is such a place: `/v/film`,
    `/v/trailer/index`, or `/v/film-1`, `/v/cats/film-1`. Not where the names
    count a series: `/v/720p/film-2` is no quality of `/v/film-1`. But a number
    may count the tracks of a video that is called like one: `/v/track-1`,
    `/v/hls/track-1`, `/v/hls/track-2` are taken for one video, and so are such
    names with "quality", "rendition" or "video1".
15. The second is called like the first with a number or a word behind it:
    `/v/film`, `/v/film-2` or `/v/lesson-1`, `/v/lesson-1-extra` within ten
    seconds. A number counts the films at once where a quality is known that has
    a size or a bitrate behind the film's name, as `/v/film_720p` or
    `/v/film_2500`. But where the qualities are numbered, as `/v/film_1`, late
    `/v/film-2` is one more of them. And where no quality is known, so is late
    `/v/film-2_720p` if that film loads no master of its own.
16. Both are called by a number of one or two digits: `/hls/99`, `/hls/98` within
    ten seconds.
17. The second has the very name of the first, in a folder below it that is
    called like a quality, a language or a bitrate, or has a word for a quality
    in its name: `/v/film`, late `/v/en/film` or `/v/cats_720p/film`.

And both are listed, but the button lags:

18. A player goes to a second video within ten seconds, and the names don't tell
    that it is one: `/v/cats`, `/v/dogs`. The button sends the first until a
    quality of the second was seen, or, if they have no masters, until one more
    comes later or the page is loaded anew. It also stays with the first where a
    quality of the second lies in a folder called like the first: `/v/track-1`,
    `/v/cats`, `/v/track-1/cats`.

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
- The oldest versions, 112 and 140, from
  [MDN's compatibility data](https://github.com/mdn/browser-compat-data/tree/main/webextensions):
  Chrome 112 has ten megabytes for `storage.session`; Firefox 127 began to ask
  for access to websites when an add-on is installed. Firefox 140 is the first
  that asks the user about the data an add-on hands on; for an older one
  [Mozilla wants](https://extensionworkshop.com/documentation/develop/firefox-builtin-data-consent/)
  a page of the add-on's own that does.
- Mozilla on [data that leaves an add-on](https://extensionworkshop.com/documentation/develop/firefox-builtin-data-consent/).
  Read again on 2027-01-01, with the names of the keys: `required` and
  `optional` in `data_collection_permissions`, which every new add-on needs.
  A program on the same computer counts as outside: the
  [policies](https://extensionworkshop.com/documentation/publish/add-on-policies/)
  "apply to any data sent to the native application as well". So the manifest
  names what the app may get. Why it does not name `technicalAndInteraction`
  is under [signing](#for-the-maintainer-signing).
- That [the address of the add-on's files](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/runtime/getURL)
  tells Firefox, and that Firefox [starts the host](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_messaging)
  with the path of its manifest and the id of the add-on, read on 2027-01-01.
- The names of the browsers, read on 2026-12-30: Microsoft on
  [detecting Edge](https://learn.microsoft.com/en-us/microsoft-edge/web-platform/user-agent-guidance),
  MDN on [brands](https://developer.mozilla.org/en-US/docs/Web/API/NavigatorUAData/brands),
  the [made-up brand](https://wicg.github.io/ua-client-hints/#create-arbitrary-brand-section)
  and [user agents](https://developer.mozilla.org/en-US/docs/Web/HTTP/Guides/Browser_detection_using_the_user_agent).
  When an extension hears that the browser starts:
  [onStartup](https://developer.chrome.com/docs/extensions/reference/api/runtime#event-onStartup)
  and [onEnabled](https://developer.chrome.com/docs/extensions/reference/api/runtime#event-onEnabled),
  which [Firefox](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/runtime)
  does not have.
- The login of a site, read on 2026-12-30. Chrome:
  [cookies](https://developer.chrome.com/docs/extensions/reference/api/cookies),
  [permissions](https://developer.chrome.com/docs/extensions/reference/api/permissions)
  on what may be optional and that it is asked for in a click, and
  [the list of permissions](https://developer.chrome.com/docs/extensions/reference/permissions-list)
  with their warnings. Edge:
  [declaring permissions](https://learn.microsoft.com/en-us/microsoft-edge/extensions/developer-guide/declare-permissions).
  Firefox:
  [optional_permissions](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/manifest.json/optional_permissions),
  which names those granted without a question,
  [permissions.request](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/permissions/request),
  [cookies](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/cookies) and
  [cookies.getAll](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/API/cookies/getAll).

Part of [All Media Downloader](https://github.com/1mrnewton/allmediadownloader).
Licensed under MIT or Apache-2.0, at your option.
