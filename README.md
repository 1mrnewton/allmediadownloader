# All Media Downloader (AMD) for desktop

A native download manager for Windows, macOS and Linux, written in Rust:

- **Accelerator**: multi-connection downloads with dynamic segmentation and resume.
- **Media extractors**: save video and audio from social and video sites. Written
  from scratch in Rust; no other downloader runs behind them.
- **Torrents**: a BitTorrent engine written from scratch.
- **gpui** desktop UI, plus a CLI on the same engine.

From the creator of the All Media Downloader iOS Shortcut (1MrNewton on RoutineHub).

> Status: early development. M2 is done: a desktop window with a download queue
> that survives restarts, on top of the multi-connection accelerator. M3 is in
> progress: links from TikTok, X, Reddit, Pinterest, Instagram and Bluesky are
> read, and shared files on Google Drive, Dropbox, OneDrive, MediaFire and
> GitHub or GitLab releases download in the app; the quality picker and
> playlists are being built. Media that a site serves only as a stream, or as
> separate video and sound, waits for M4. The window has its new look in a
> dark and a light theme. See [ROADMAP.md](ROADMAP.md).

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
| `crates/allmedia-signed` | One envelope for signed files, checked with ed25519, no I/O |
| `crates/allmedia-patches` | Fetches, checks and caches signed values that fix a site without a release |
| `crates/allmedia-js` | Small JavaScript sandbox for a site's own player code |
| `crates/allmedia-media` | Media operations as data, the backend trait and the router |
| `crates/allmedia-media-cutlass` | Media backend in pure Rust: MP4 merge, join and audio extraction |
| `crates/allmedia-torrent` | BitTorrent: `.torrent` files, magnet links, trackers, the peer protocol |
| `crates/allmedia-store` | SQLite storage for jobs and settings |
| `crates/allmedia-core` | The download queue: one actor, events, persistence, crash recovery |
| `crates/allmedia-ipc` | One running app: a lock and a local socket that hands links to it |
| `crates/allmedia-log` | The log file of the apps |
| `crates/allmedia-testkit` | Local test server used by the tests |
| `apps/allmedia-desktop` | The gpui desktop app (`allmedia`) |
| `apps/allmedia-cli` | The `amd` command-line tool |
| `apps/allmedia-sign` | The maintainer's tool that signs patch files; not shipped |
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
`-f 'b[res<=?720]'`), `-c CONNECTIONS`, `-l 2M` (speed limit), `-H 'Name: value'`.
`amd --help` lists them all.

## Develop

```bash
cargo test --workspace                                # offline tests
cargo test --workspace --no-fail-fast -- --ignored    # tests that need the internet
cargo clippy --workspace --all-targets
cargo fmt --all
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
at your option. Every crate in `crates/` is published separately and can be used
in any project.
