# All Media Downloader (AMD) for desktop

A native download manager for Windows, macOS and Linux, written in Rust:

- **Accelerator**: multi-connection downloads with dynamic segmentation and resume.
- **Media extractors**: save video and audio from social and video sites. Written
  from scratch in Rust; no other downloader runs behind them.
- **Torrents**: a BitTorrent engine written from scratch.
- **gpui** desktop UI, plus a CLI on the same engine.

From the creator of the All Media Downloader iOS Shortcut (1MrNewton on RoutineHub).

> Status: early development, no release yet. What works on `dev`: a desktop
> window with a download queue that survives restarts, on top of the
> multi-connection accelerator; links from TikTok, X, Reddit, Pinterest,
> Instagram and Bluesky; shared files on Google Drive, Dropbox, OneDrive,
> MediaFire and GitHub or GitLab releases; playlists, a choice of quality, and
> HLS and DASH streams as one file. Settings, a schedule and folders by kind of
> file have their window. Torrents run in the window. The app goes on in the
> menu bar when its window is closed, can take cookies for posts that need a
> login, and offers links you copy if you want that. The browser extension is
> built and not yet tried in a real browser. Tried on macOS only. See
> [ROADMAP.md](ROADMAP.md).

## Layout

| Path | What it is |
|---|---|
| `crates/allmedia-types` | Plain data types shared by every crate |
| `crates/allmedia-net` | Shared HTTP client, per-host connection limits, retries |
| `crates/allmedia-engine` | The download accelerator: segments, resume, link refresh, speed limits |
| `crates/allmedia-extract` | Extractor framework: registry, format selector, generic page extractor |
| `crates/allmedia-extractors` | Site extractors, one file per site |
| `crates/allmedia-hls` | HLS playlist parser and AES-128 for openly keyed streams, no I/O |
| `crates/allmedia-dash` | DASH manifest parser, no I/O |
| `crates/allmedia-stream` | Fetches a stream's segments in parallel, with resume |
| `crates/allmedia-assemble` | One download made of several parts, put together at the end |
| `crates/allmedia-signed` | One envelope for signed files, checked with ed25519, no I/O |
| `crates/allmedia-patches` | Fetches, checks and caches signed values that fix a site without a release |
| `crates/allmedia-scripts` | Site extractors as signed scripts: runs them step by step in the sandbox and makes their requests |
| `crates/allmedia-update` | Finds, downloads and checks a new version of the app, and puts it in place |
| `crates/allmedia-js` | Small JavaScript sandbox for a site's own player code |
| `crates/allmedia-media` | Media operations as data, the backend trait and the router |
| `crates/allmedia-media-cutlass` | Media backend in pure Rust: merges, joins and converts MP4, MPEG-TS, WebM, MKV, AAC and MP3 |
| `crates/allmedia-media-ffmpeg` | Media backend that runs the ffmpeg you have installed, for what the other can't do yet |
| `crates/allmedia-media-parity` | Test suite: the same jobs through both media backends, outputs compared |
| `crates/allmedia-torrent` | BitTorrent: `.torrent` files, magnet links, trackers, the peer protocol, pieces on disk |
| `crates/allmedia-files` | Private folders, files replaced whole, file identity, and where the app keeps its data |
| `crates/allmedia-store` | SQLite storage for jobs and settings |
| `crates/allmedia-thumbs` | Fetches thumbnails safely and keeps them in a folder with a cap |
| `crates/allmedia-core` | The download queue: one actor, events, persistence, crash recovery |
| `crates/allmedia-settings` | The settings as plain data: defaults, limits, categories and the schedule, no I/O |
| `crates/allmedia-ipc` | One running app: a lock and a local socket that hands links to it |
| `crates/allmedia-cookies` | Cookies you hand over, per site: `cookies.txt` files and a small jar |
| `crates/allmedia-log` | The log file of the apps, and crash reports kept on this computer |
| `crates/allmedia-notify` | System notifications, and keeping the computer awake |
| `crates/allmedia-tray` | The icon in the menu bar or the system tray, with its menu |
| `crates/allmedia-testkit` | Local test server used by the tests |
| `apps/allmedia-desktop` | The gpui desktop app (`allmedia`) |
| `apps/allmedia-cli` | The `amd` command-line tool |
| `apps/allmedia-native-host` | The small program a browser starts to hand links to the app |
| `apps/allmedia-sign` | The maintainer's tool that signs patch files, update manifests and extractor scripts; not shipped |
| `extensions/browser` | The extension for Chrome, Edge and Firefox: catches the videos on a page and hands links to the app. Plain JavaScript, no build step |
| `ROADMAP.md` | Milestones and what's next |

More crates arrive milestone by milestone; see [ROADMAP.md](ROADMAP.md).

## Try it

```bash
cargo run --release -p allmedia-desktop
cargo run --release -p allmedia-cli -- get https://example.com/big.iso
cargo run --release -p allmedia-cli -- info https://example.com/big.iso
```

Ctrl-C pauses and saves progress; run the same command again to resume.
Options: `-o FILE`, `-d DIR`, `-f FORMAT` (which quality of a page's media, such as
`-f 'b[res<=?720]'`), `--items 1,3-5` (which items of a list), `-c CONNECTIONS`, `-l 2M` (speed limit), `-H 'Name: value'`,
`-v` (more in the log).
`amd --help` lists them all.

## Develop

```bash
cargo test --workspace                                # offline tests
cargo test --workspace --no-fail-fast -- --ignored    # tests that need the internet
cargo clippy --workspace --all-targets
cargo fmt --all
(cd extensions/browser && bun test)                   # the browser extension, needs Bun
```

A plain `cargo run` uses your real data and Downloads folders. To try a build
without touching them:

```bash
ALLMEDIA_DATA_DIR=target/try/data ALLMEDIA_DOWNLOAD_DIR=target/try/dl cargo run -p allmedia-desktop
```

The ignored tests talk to real sites, which can refuse or change on any day. A
few of them need `ffmpeg` and `ffprobe` installed instead of the internet.

## Ground rules

- **Few dependencies.** Small, well-specified things are written here. A new crate
  needs a reason, written next to it in the manifest.
- **No DRM circumvention.** Ever.
- Users are responsible for what they download and must respect the terms
  and copyright of the sites they use.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT),
at your option. The crates in `crates/` that are of use elsewhere are meant to be
published one by one and can be used in any project. The ones marked
`publish = false` belong to this app.
