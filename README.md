# All Media Downloader (AMD) for desktop

A native download manager for Windows, macOS and Linux, written in Rust:

- **Accelerator**: multi-connection downloads with dynamic segmentation and resume.
- **Media extractors**: save video and audio from social and video sites. Written
  from scratch in Rust, no yt-dlp dependency.
- **Torrents**: a BitTorrent engine written from scratch.
- **gpui** desktop UI, plus a CLI on the same engine.

From the creator of the All Media Downloader iOS Shortcut (1MrNewton on RoutineHub).

> Status: early development. M1 done: the `amd` CLI downloads files with
> multiple connections, pause and resume. No media extraction or GUI yet.

## Layout

| Path | What it is |
|---|---|
| `crates/allmedia-types` | Plain data types shared by every crate |
| `crates/allmedia-net` | Shared HTTP client, per-host connection limits, retries |
| `crates/allmedia-engine` | The download accelerator: segments, resume, link refresh, speed limits |
| `apps/allmedia-cli` | The `amd` command-line tool |
| `docs/ARCHITECTURE.md` | Full design, dependency policy and roadmap |

More crates arrive milestone by milestone; see the roadmap in the architecture doc.

## Try it

```bash
cargo run --release -p allmedia-cli -- get https://example.com/big.iso
cargo run --release -p allmedia-cli -- info https://example.com/big.iso
```

Ctrl-C pauses and saves progress; run the same command again to resume.
Options: `-o FILE`, `-d DIR`, `-c CONNECTIONS`, `-l 2M` (speed limit), `-H 'Name: value'`.

## Develop

```bash
cargo test --workspace                 # offline tests
cargo test --workspace -- --ignored    # tests that need the internet
cargo clippy --workspace --all-targets
cargo fmt --all
```

## Ground rules

- **Few dependencies.** Read §2.2 of the architecture doc before adding a crate.
- **No DRM circumvention.** Ever.
- Users are responsible for what they download and must respect the terms
  and copyright of the sites they use.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT),
at your option. Every crate in `crates/` is published separately and can be used
in any project.
