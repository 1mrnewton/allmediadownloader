# Roadmap

All Media Downloader for the desktop is built in milestones. Each milestone
ends with something that runs and has been checked against real downloads,
not just tests. The design behind every item is in the project's design notes,
which are kept outside the repository; section numbers (§) below point there.

Status legend: ✅ done · 🚧 in progress · ⏳ next · ○ planned

| | Milestone | In one line |
|---|---|---|
| ✅ | [M0 Foundation](#m0-foundation-) | Workspace, shared types, HTTP client, CI |
| ✅ | [M1 Accelerator](#m1-accelerator-) | Multi-connection downloads with resume, and the `amd` CLI |
| ✅ | [M2 Core + desktop window](#m2-core--desktop-window-) | Queue, persistence and crash recovery behind a gpui window |
| 🚧 | [M3 Extractors I](#m3-extractors-i-) | Paste a TikTok/X/Reddit link, get the video |
| 🚧 | [Design: the new look](#design-the-new-look-) | The window rebuilt to the design system: two themes, ruled rows, the segment bar |
| 🚧 | [M4 Streams + YouTube](#m4-streams--youtube-) | HLS/DASH, merging on Cutlass, YouTube |
| 🚧 | [M5 Browser](#m5-browser-) | Extension that catches videos on a page, native host, single instance, clipboard |
| 🚧 | [M6 Torrents](#m6-torrents-) | BitTorrent engine written from scratch |
| 🚧 | [M7 Polish & ship](#m7-polish--ship-) | Scheduler, tray, installers, signed releases, updates |
| 🚧 | [M8 Live fixes](#m8-live-fixes-) | Fix broken sites without a new release |
| 🚧 | [Ongoing: Cutlass swap](#ongoing-cutlass-swap) | Move each media operation from ffmpeg to Cutlass |

The order matters: M3 doesn't need streams, M4 needs M3's contract, M5 needs
the core from M2, and M6 is independent enough to start any time after M2.

---

## M0 Foundation ✅

- [x] Cargo workspace (Rust 2024, resolver 3), shared lints, `rustfmt`/`clippy` config
- [x] `allmedia-types`: plain data shared by every crate
- [x] `allmedia-net`: one HTTP client (reqwest + rustls/ring), per-host connection limits, retries
- [x] CI: fmt, clippy (`-D warnings`) and tests on Windows, macOS and Linux
- [x] Dual license MIT OR Apache-2.0; dependency policy (§2.2)

**Carried over** (parked, fix later):
- [ ] CI green on all three systems. On its first run on GitHub (2026-12-25) fmt, clippy and the macOS tests passed. The Linux tests can't link the desktop app until the runner has `libxcb1-dev`, `libxkbcommon-dev` and `libxkbcommon-x11-dev`; the install step is in `ci.yml` but has not run yet. The Windows tests have not finished a run yet
- [ ] Turn the nightly run back on when the repository goes public

## M1 Accelerator ✅

- [x] `allmedia-engine`: probe, dynamic segmentation (IDM-style splitting), positional writes
- [x] Resume that survives restarts; link refresh when a URL expires
- [x] Global speed limiter; handling for servers that cap connections
- [x] `amd get` / `amd info` in `allmedia-cli`
- [x] `allmedia-testkit`: local test server (ranges, throttling, failures)

**Verified:** a real 70 MiB download, paused and resumed, SHA-256 matching the official sum.

**Carried over** (found when the code was mapped on 2026-12-25; each was reproduced with a test):
- [x] A resume checks its partial file first: if the file is missing or shorter than expected, the download starts over instead of finishing as a corrupt file
- [x] A refreshed link must be the same file: the size and the validators are checked on every range reply
- [x] Cookies and `Authorization` are not sent on to another host after a redirect
- [x] Retries count failures in a row, so a slow connection that keeps making progress never fails the download
- [x] Long file names are shortened to fit the file system, keeping the extension

**Found by the first end-to-end test** (2026-12-25; each with steps to repeat it):
- [x] A user name and password inside a link are sent with every request for the file, not only the first
- [x] Downloads from one host share its connections: a new download gets its share at once instead of waiting for the others to finish
- [x] A speed limit is shared evenly between downloads, including a download on a single connection
- [x] Speed and time left hold steady on a steady transfer

**Found by the second end-to-end test** (2026-12-25):
- [x] A finished download never replaces a file that appeared at its place meanwhile, and two downloads started together never share a partial file
- [x] A server that refuses extra connections with 403 is treated like one that says 429 or 503, not as an expired link, also when it allows a single one
- [x] A download that cannot fit on the disk says so before it starts
- [x] File names from the server are read in every usual form by one shared reader, and a name cannot hide its real extension with text-direction characters
- [x] The time left follows a change of speed within seconds

**Found by the third and fourth end-to-end tests** (2026-12-25):
- [x] A server that answers `If-Range` with the whole file although nothing changed (GitLab's release files), or that sends another ETag with every reply, can be downloaded from
- [x] After an expired link is refreshed, the download goes on with all its connections
- [x] Every header given with a link stays with the link's own site when a redirect leads elsewhere
- [x] Each part of a file travels over a connection of its own, also where the server speaks HTTP/2

**Found by the fifth to seventh end-to-end tests** (2026-12-26):
- [x] A file that a server keeps packed (`Content-Encoding`) is saved whole and as the server has it

**Found by the tests of 2026-12-30:**
- [ ] A server that says how long to wait is not asked again before that; the download says so and goes on by itself afterwards

## M2 Core + desktop window ✅

- [x] `allmedia-store`: SQLite on its own thread, WAL, numbered migrations
- [x] `allmedia-core`: one actor owning all jobs; queue with `max_active`; progress events (~10 Hz); saves every ~2 s
- [x] Crash recovery: running jobs come back queued; graceful shutdown pauses and saves
- [x] Persisted settings (speed limit, max active downloads)
- [x] gpui window: link input, live list (virtualized), pause/resume/remove, reveal in folder, Pause all / Resume all

**Verified:** two real downloads (20 MB and 270 MB) survived two hard kills,
both SHA-256 sums matched the official ones.

**Carried over** (small, do alongside M3):
- [ ] Check Cmd-Q / window close end to end in the real app (covered by tests only so far)
- [x] Redesigned window: sidebar with filters and a live speed graph, card rows with file-type icons, "…" on long names, pop-up errors
- [x] Move `allmedia-cli` onto `allmedia-core` so the CLI and the app share one path: `amd get` and `amd info`
- [x] Update the README status and layout table for M2
- [x] A failure before the download starts (extraction or probe) keeps the saved progress
- [x] A job task that crashes fails its job and frees its queue slot
- [x] Removing a job with its files also deletes a file that finished at that moment
- [x] One unreadable row in the database no longer stops the app from starting
- [x] A second copy of the app cannot run the same downloads into the same files (until M5's single instance, the database is opened by one process only)
- [x] Warnings from the core and the engine reach a log file: the app and the CLI each install a log writer
- [x] Pause all and Resume all say when a download refused

**Found by the second end-to-end test** (2026-12-25):
- [x] `amd` exits with an error whenever the file is not complete, says at once what it is doing, and its messages name the file, the folder and the next step

**Found by the fifth to seventh end-to-end tests** (2026-12-26):
- [x] Removing a download with its files deletes only the file it made, never one the user put in its place later

**Found by the tests of 2026-12-30:**
- [ ] A page is read and its choice offered while other downloads fill all places

## M3 Extractors I 🚧

Goal: paste a link from a supported site and get the media file, at the
quality the user picks. Every extractor is written from scratch (§5); other
projects are used only as a reference for how a site works.

**Framework**
- [x] `allmedia-extract`: the `Extractor` trait, `Extraction` (media / playlist / redirect), `ExtractCx`, `Registry` with hand-offs between sites
- [x] Format selector: a small selector language (`bv*+ba/b`, `b[height<=720]`, `ba[ext=m4a]`) plus presets (Best, max height, Compatible, Audio)
- [x] Volatile values read from a `PatchSet` with compiled-in defaults, so M8 can override them later
- [x] Generic extractor (last fallback): direct media links, Open Graph, Twitter cards, JSON-LD, `<video>`/`<audio>`, linked HLS/DASH manifests
- [x] Offline tests (inline fixtures and a local page server)
- [x] Live tests per site behind `--ignored` (`tests/<site>_live.rs`; nightly CI job still to add)
- [x] An extractor can hand back a plain file (name, size, link, headers), so cloud links download through the accelerator
- [x] Requests beyond GET for API sites (POST, JSON bodies), and error replies whose body and headers can be read
- [x] Selector fixes: a portrait video counts by its short side, a file that already has sound is not merged with a second audio track, silent video can be picked
- [x] `html::unescape` no longer panics on text with multi-byte characters

**Sites** (each starts with `docs/extractors/<site>.md`)
- [x] TikTok: videos, short links, embeds; every encoded quality (H.264/H.265) plus the sound. Photo posts and profiles later
- [x] X / Twitter
- [x] Bluesky
- [x] Reddit
- [x] Pinterest
- [x] Instagram (public posts; login-gated posts wait for cookie import in M5). The larger encodings are listed; most carry picture and sound apart, so they download once merging works (M4)
- [x] Cloud links: Google Drive (incl. the virus-scan confirm page), Dropbox, OneDrive, MediaFire, GitHub/GitLab releases
- [x] Fixes from the first end-to-end test: a direct `v.redd.it` link says plainly what it can offer (the site does not let us look up its post without signing in); Pinterest lists the size the file really has; an estimated size is marked as one; profiles, listings and dead short links get a message that says what they are; one shared copy of the helpers the sites repeat
- [x] A link whose name is clearly a file downloads even when the server calls it a web page

**Core + UI**
- [x] `allmedia-core` runs every new link through the extractors: page → pick format (`CoreConfig::format`) → engine; plain files download as before. Re-extracts on resume, so expired media links refresh
- [x] Clear failures for streams-only media and pages without media
- [x] DRM is reported: a stream whose manifest names Widevine, FairPlay or PlayReady, and every link to a film and TV streaming service, answer "DRM-protected" and offer nothing to download
- [x] Add flow: a "Finding media" row appears at once, then a format sheet (presets first, full list on demand)
- [x] Remember the chosen format per job, so a resume can't switch formats if the site's list changes
- [x] File names from the media's title
- [x] Titles and thumbnails in the list
- [x] Playlists / folders expand into one job per entry. Which entries are wanted is chosen in one sheet in the app, and with `amd get --items`
- [x] A page with several videos offers each of them, not one video in several qualities, and downloads each
- [x] Pages in other encodings than UTF-8 give readable titles
- [x] A page the server sends as an attachment is saved as the file it is
- [x] `amd info <link>` lists formats and marks the default pick
- [x] `amd get -f <selector>`
- [x] The headers that came with a link (Referer, cookies) reach the extractor and the download
- [x] The best file of a page is the default: sizes, codecs and labels a page states about its files are read; of equal files an MP4 wins, then the first
- [x] A page of a kind that isn't supported (a profile, a tag, a repository), a paid service and a preview clip are named as what they are
- [x] A link that expires in the middle of a download is refreshed by extracting again
- [x] Failures carry a kind (sign-in needed, not found, blocked in this country, DRM, needs M4, no network), not only text

**Done when:** a link from each listed site downloads in the app and the
CLI, and the formats offered match what the site actually serves.

**Not in M3:** anything that needs merging video + audio or HLS/DASH (that's M4).
Sites that only serve those get "needs M4" until then.

## Design: the new look 🚧

The window's first look (dark, violet gradient, cards) is replaced by a planned
design. Colours, type, spacing, components, motion and wording are set in the
design system (`docs/DESIGN.md`, kept with the other design notes); the app
reads every value from tokens in `apps/allmedia-desktop/src/theme.rs`. This
runs alongside the milestones. The format sheet (M3), the torrent sheet (M6)
and the details pane, settings and tray (M7) are built to the same design.

- [x] Tokens for a dark and a light theme that follow the system setting; the bundled typeface; a test that recomputes every contrast pair
- [x] The old look is gone everywhere: violet accent, gradients, glow, window blur, cards
- [x] Main window to the design: sidebar with filters and the speed meter, toolbar and link field, list header, two-line rows with the segment bar, which draws the real ranges on disk, status bar, empty states
- [x] Icons redrawn as one 16 px outline set, plus the 12 px state marks
- [x] Controls: buttons, inputs, menus, tooltips, toasts and banners, dialogs, one focus ring, with a gallery (`cargo run -p allmedia-desktop --example widgets`)
- [x] Rows can be selected and have a menu; removing asks first when it deletes data, in every case
- [ ] Keyboard: every action reachable, the shortcuts, the macOS menu bar. The list, the sidebar, the toolbar, the dialogs and the menu bar work; the sheets follow
- [x] Closing the window, quitting and a failed start behave as designed
- [x] The core supplies what the rows show: source host, chosen format, queue position, times, error kinds, the ranges on disk, the free disk space and "no network" for the app as a whole

**Done when:** the reviewer's checklist at the end of the design system
passes on the running app, in both themes.

## M4 Streams + YouTube 🚧

- [x] `allmedia-media`: operations as data, the backend trait and the router (§7.2–7.4)
- [x] `allmedia-hls`: HLS playlist parser (master and media playlists, keys and protection), no I/O
- [x] `allmedia-dash`: DASH manifest parser, no I/O
- [x] HLS and DASH fetchers (parallel segments, AES-128 HLS)
- [x] HLS, DASH and separate picture and sound download as one file through the core
- [x] A stream behaves like a file: its percentage, size and time left can be trusted, it keeps to the speed limit from the start, and a pause keeps what is on disk
- [x] `allmedia-media-cutlass`: MP4 + AAC paths (merge, fMP4 → MP4, audio to M4A)
- [x] `allmedia-media-ffmpeg`: everything Cutlass doesn't cover yet, using the user's installed ffmpeg; without one the failure says so, and the settings say how to install it (§7.5.1)
- [x] Conformance suite: the same inputs through both backends, outputs compared (§7.5)
- [x] What the suite found in the Cutlass backend: HEVC named so that Apple's players open it, the shape of the pixels, a picture stored on its side (a title in the input is kept once the backend writes tags, see [Cutlass swap](#ongoing-cutlass-swap))
- [x] `allmedia-js`: a JS sandbox for a site's own player code, with limits on time, stack and memory (what it cannot promise is in its README)
- [ ] YouTube: fast innertube path, plus the full player-JS path and PO tokens. A watch page is read and every refusal is told apart (done). Asking for the video's links is on hold: the site answers with a sign-in demand
- [x] Sites from M3 that needed merging or streams switched on: X, Bluesky, Reddit, Pinterest and Instagram offer the qualities inside their HLS streams
- [ ] Subtitles: read, joined from the pieces of a stream, and saved beside the video in the language chosen
- [x] DRM detected and reported, never bypassed: also inside the stream fetchers and for media files that turn out to be protected

**Done when:** YouTube up to 4K and the HLS/DASH sites download and play,
with MP4 output produced by Cutlass and no ffmpeg installed.

## M5 Browser 🚧

- [x] `allmedia-ipc`: single instance; a second launch forwards its links to the running app
- [ ] `allmedia-native-host` + manifests for Chrome, Edge, Firefox. The program is built and puts its manifests in place itself, and the app has it do so from "Set up…" in its settings, which also say whether the extension was heard; not yet tried in a real browser
- [ ] MV3 extension: take over browser downloads, "Download with AMD" menu. Built (`extensions/browser`) and tested with a stand-in for the browser, like everything below that the extension does by itself; not yet tried in a real browser
- [ ] Install route for the extension, which is not published on the Chrome Web Store: Chrome on Windows and macOS installs self-hosted extensions only through enterprise policy, which leaves "Load unpacked" in developer mode; Firefox takes a self-hosted `.xpi` signed through AMO as unlisted (§15). The settings lead through "Load unpacked", and the packages bring the folder for it; the signed add-on is still to come, so Firefox forgets the extension when it is closed
- [x] Link refresh for expired, session-bound links: through the browser, or with another link the user pastes. The download goes on only if the link leads to the same file
- [x] Opt-in cookies for login-gated media: handed over by the extension for one site when the user asks, or read from a `cookies.txt` file the user picks. The app itself opens no browser's cookie store and no keychain. The core keeps them and sends each to its own site only
- [x] Opt-in clipboard monitor

**Catch videos playing on a page** (the "Download this video" button, as in IDM; §8)
- [ ] Extension watches each tab's requests (`webRequest`, observe only) for media files and for HLS (`.m3u8`) / DASH (`.mpd`) manifests, by file extension and MIME type; also reads `<video>` / `<audio>` tags that have a direct `src`
- [ ] One entry per video per tab: skip stream segments, ads and tiny clips; clear the list when the tab navigates
- [ ] "Download this video" button next to the player, and a count on the toolbar icon that opens the list of what was caught
- [ ] Hand-off to the app through the native host: media link, page link, page title and the headers the browser sent (Referer, Origin). The extension and the host send all of it, and the app keeps the page and its title; not yet tried in a real browser
- [x] In the app: a page from a supported site goes to its extractor; anything else downloads from the caught link. A file goes to the accelerator, a manifest to the M4 fetchers, with its qualities shown in the format sheet from M3
- [ ] DRM-protected video (Netflix and other film and TV streaming): the button says so and nothing downloads
- [ ] Switch it off per site or everywhere

Direct files need only the accelerator (M1). HLS/DASH needs the fetchers and
merging from M4.

**Done when:** a direct MP4 and an HLS video on test pages, and a YouTube
video, each show the button and download in the app, on Chrome and Firefox.

**Limits:** the extension is not published on the Chrome Web Store, so the
store's rules put no limit on which sites the button works on. YouTube is
caught like any other site, with the page link going to the YouTube
extractor from M4. The limit is DRM: Netflix and other film and TV streaming
services protect their video, and AMD reports that and downloads nothing
(see [Never](#never)).

## M6 Torrents 🚧

Written from scratch on tokio (§9). Likely split in two:

**M6a: trackers + peers**
- [x] `bencode` (keeps raw `info` bytes for the infohash), `metainfo`, `magnet`
- [x] HTTP and UDP trackers
- [x] Peer wire protocol, extension protocol, fast extension
- [x] Piece picker (rarest first, endgame, sequential); SHA-1 checks and multi-file storage
- [x] Choking and upload slots
- [x] A session that downloads and seeds with peers from trackers, resumes, and limits its connections
- [x] Torrents as a job kind in the core: queue, limits, choice of files, seeding, restarts
- [x] File selection in the UI: a magnet link or a `.torrent` file opens the sheet, and the list and the details show the torrent running

**M6b: trackerless + extras**
- [x] DHT (BEP 5); its nodes can be saved and handed back at the next start
- [x] Magnet metadata from peers (BEP 9)
- [x] Peer exchange (PEX)
- [x] Web seeds (BEP 19)
- [ ] Seed ratio / time limits, port setting, per-torrent speed limits. The core has all of them; the window shows them next
- [x] `magnet:` and `.torrent` handlers: the app takes the links and files that the system hands it, and the packages name it for them

**Done when:** two AMD instances swap a torrent over localhost, and AMD
downloads a public Linux ISO by magnet alongside a real client (interop test).
Both have run: two instances swap a torrent in every test run, and on 2026-12-30
a 235 MB Linux image came by magnet from other programs in the public swarm,
twice, with the published SHA-256.

**Later:** uTP, UPnP/NAT-PMP, v2/hybrid torrents, encryption, IPv6 DHT.

## M7 Polish & ship 🚧

- [ ] Sidebar (All / Downloading / Completed / Queues / Categories / Torrents) and a details pane with the segment bar and speed graph. The details pane is done, and the core keeps several queues, each with its own number of downloads at once; the sidebar shows them next
- [x] Settings window; scheduler; categories (rules → folder), each with its section in the window
- [x] Post-download actions: a command after a download, and showing the file, sleep or shutdown when everything has finished. Sleep is not offered on Windows; the real sleep and shutdown were tried with stand-ins only
- [x] Tray / menu bar and notifications: the icon and its menu, downloads that go on when the window is closed, notifications, and the computer kept awake while something downloads
- [ ] Installers: signed and notarized `.dmg`, signed `.msi` (SignPath), AppImage and `.deb`. Scripts build the macOS bundle and `.dmg`, the `.deb` and the AppImage, and the sources of the `.msi` are written, all unsigned. The Linux and Windows ones have not been tried on those systems
- [ ] Installers register the native host, `magnet:`, `.torrent` and `allmedia:` links. All of them do so now; only the macOS bundle was made and checked, and none was installed
- [ ] Self-update from GitHub Releases with a signed manifest. The library finds, downloads and checks an update and puts it in place on each system (done, tried with stand-ins on macOS only); the app uses it next
- [x] Local crash reports → prefilled GitHub issue
- [ ] Publish the reusable `allmedia-*` crates to crates.io

**Done when:** a 1.0 release a non-developer can install and use on all three OSes.

## M8 Live fixes 🚧

- [ ] `allmedia-patches`: fetch the signed patch file from GitHub, check its ed25519 signature, cache it (§6). The core fetches the file, checks it and uses it at once, and the app and `amd` have it switched on (done). It needs the maintainer's key and an address
- [x] Offline signing tool for the maintainer
- [x] If constants aren't enough: signed JS extractors running in `allmedia-js`, step by step (`allmedia-scripts`), in place of a built-in one or beside them

**Done when:** a broken site's `doc_id` or client version can be fixed by
publishing a patch file, with no app release.

## Ongoing: Cutlass swap

Each time Cutlass ships something on this list, implement it in
`allmedia-media-cutlass`, pass the conformance suite, and route it away from
ffmpeg (§7.6):

- [x] Raw AAC files (`cutlass-adts`)
- [ ] Opus (`cutlass-opus`)
- [x] MP3 conversion (`cutlass-mp3`, `cutlass-aac`), from AAC-LC; other sounds still need ffmpeg
- [x] WebM / MKV (`cutlass-matroska`)
- [x] HLS with MPEG-TS segments (`cutlass-mpegts`)
- [ ] MP4 tags and cover art (`ilst` / `covr`)
- [ ] A copied AAC track starts at the right moment in Apple's players too
- [ ] Publish Cutlass's format crates to crates.io (needed before `allmedia-media-cutlass` can be published)

Not on the list any more: subtitles inside the video. The app saves them as a
file beside it (see [M4](#m4-streams--youtube-)), which every player reads, so
nothing asks a backend to write them.

When nothing routes to ffmpeg any more, delete `allmedia-media-ffmpeg`.

---

## Never

- DRM circumvention (Widevine, FairPlay, PlayReady)
- A hosted backend, accounts, telemetry or a paid tier
- Bundled third-party API keys or a bundled ffmpeg
