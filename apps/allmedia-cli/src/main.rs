//! `amd`, the All Media Downloader command-line tool.
//!
//! At M1 it drives `allmedia-engine` directly. From M2 on it goes through
//! `allmedia-core` like the desktop app (see docs/ARCHITECTURE.md §2).

mod args;
mod resume;
mod ui;

use std::{
    io::IsTerminal,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_engine::{
    DownloadOptions, DownloadRequest, Engine, Outcome, ProbeInfo, RateLimiter, SourceRequest,
    SpeedMeter, UrlSource,
};
use allmedia_extract::{
    ExtractCx, ExtractError, Extraction, Selection, Selector,
    types::{FormatKind, MediaInfo, Protocol},
};
use allmedia_net::{Net, NetConfig, Url};
use args::{Command, GetArgs};

fn main() -> ExitCode {
    let command = match args::parse(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}\n\nRun `amd --help` for usage.");
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: couldn't start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(async {
        match command {
            Command::Help => {
                println!("{}", args::USAGE);
                Ok(())
            }
            Command::Version => {
                println!("amd {}", env!("CARGO_PKG_VERSION"));
                Ok(())
            }
            Command::Info { url } => info(&url).await,
            Command::Get(g) => get(g).await,
        }
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn engine() -> Result<Engine> {
    Ok(Engine::new(Net::new(&NetConfig::default())?))
}

fn parse_url(s: &str) -> Result<Url> {
    let url = Url::parse(s).map_err(|e| format!("`{s}` isn't a valid URL: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "only http and https links are supported, got `{}`",
            url.scheme()
        )
        .into());
    }
    Ok(url)
}

async fn info(url: &str) -> Result<()> {
    let url = parse_url(url)?;
    let cx = ExtractCx::new(Net::new(&NetConfig::default())?);
    match allmedia_extractors::registry().extract(&cx, &url).await {
        Ok(Extraction::Media(media)) => {
            print_media(&media);
            Ok(())
        }
        Ok(Extraction::File(file)) => {
            println!("name:        {}", file.name);
            println!("site:        {}", file.extractor);
            println!(
                "size:        {}",
                file.size.map_or("unknown".into(), |t| format!(
                    "{} ({t} bytes)",
                    ui::bytes(t)
                ))
            );
            println!("link:        {}", file.url);
            Ok(())
        }
        Ok(Extraction::Playlist(list)) => {
            println!("playlist:    {}", list.title.as_deref().unwrap_or(&list.id));
            println!("entries:     {}", list.entries.len());
            Ok(())
        }
        Ok(Extraction::Redirect(to)) => Err(format!("redirected to {to}").into()),
        Err(ExtractError::PlainFile(_)) => file_info(url).await,
        Err(e) => Err(e.into()),
    }
}

/// The app's default pick (`allmedia_core::DEFAULT_FORMAT`): single files
/// only until merging lands.
const PICK: &str = "b/ba";

fn print_media(m: &MediaInfo) {
    println!("title:       {}", m.title);
    println!("site:        {}", m.extractor);
    if let Some(ms) = m.duration_ms {
        println!("duration:    {}", ui::duration(ms / 1000));
    }
    if m.drm {
        println!("drm:         yes (can't be downloaded)");
    }
    let pick = Selector::parse(PICK)
        .ok()
        .and_then(|s| s.select(&m.formats, m.duration_ms));
    let picked = |id: &str| match &pick {
        Some(Selection::Single(f)) => f.id == id,
        Some(Selection::Merge { video, audio }) => video.id == id || audio.id == id,
        None => false,
    };
    println!();
    println!(
        "  {:<20} {:<5} {:<11} {:<6} {:>9}  note",
        "id", "ext", "resolution", "proto", "size"
    );
    for f in &m.formats {
        let res = match (f.width, f.height, f.kind) {
            (_, _, FormatKind::AudioOnly) => "audio only".to_owned(),
            (Some(w), Some(h), _) => format!("{w}x{h}"),
            (None, Some(h), _) => format!("{h}p"),
            _ => "?".to_owned(),
        };
        let proto = match f.protocol {
            Protocol::Http => "http",
            Protocol::Hls => "hls",
            Protocol::Dash => "dash",
        };
        let size = f
            .estimated_size(m.duration_ms)
            .map_or_else(|| "?".to_owned(), ui::bytes);
        println!(
            "{} {:<20} {:<5} {:<11} {:<6} {:>9}  {}",
            if picked(&f.id) { "*" } else { " " },
            f.id,
            f.ext,
            res,
            proto,
            size,
            f.note.as_deref().unwrap_or("")
        );
    }
    println!("\n* = what the app downloads by default ({PICK})");
}

async fn file_info(url: Url) -> Result<()> {
    let source = UrlSource::new(url.clone());
    let p = engine()?.probe(&source).await?;
    println!("name:        {}", p.filename);
    println!(
        "size:        {}",
        p.total.map_or("unknown".into(), |t| format!(
            "{} ({t} bytes)",
            ui::bytes(t)
        ))
    );
    println!(
        "resumable:   {}",
        if p.segmentable() {
            "yes (multi-connection)"
        } else {
            "no (single connection)"
        }
    );
    if let Some(etag) = &p.etag {
        println!("etag:        {etag}");
    }
    if let Some(lm) = &p.last_modified {
        println!("modified:    {lm}");
    }
    if p.url != url {
        println!("final url:   {}", p.url);
    }
    Ok(())
}

async fn get(args: GetArgs) -> Result<()> {
    let url = parse_url(&args.url)?;
    let mut req = SourceRequest::new(url);
    for (k, v) in &args.headers {
        req = req.header(k.clone(), v.clone());
    }
    let source = Arc::new(UrlSource(req));
    let engine = engine()?;

    // Ctrl-C works from the very start, including while the server is slow
    // to answer the first request.
    let probe = tokio::select! {
        probe = engine.probe(source.as_ref()) => probe?,
        _ = tokio::signal::ctrl_c() => {
            eprintln!("Cancelled before the download started.");
            return Ok(());
        }
    };
    let dest = destination(&args, &probe)?;
    let part = resume::part_path(&dest);
    let state_path = resume::state_path(&dest);
    let resume_state = resume::load(&state_path, &part);

    match &resume_state {
        Some(s) => eprintln!(
            "Resuming {} ({} of {} already done)",
            dest.display(),
            ui::bytes(s.downloaded()),
            ui::bytes(s.total)
        ),
        None => eprintln!(
            "Downloading {} ({})",
            dest.display(),
            probe.total.map_or("size unknown".into(), ui::bytes)
        ),
    }
    if !probe.segmentable() {
        eprintln!(
            "Note: the server doesn't support ranges, so this uses one connection and can't resume."
        );
    }

    let options = DownloadOptions {
        connections: args.connections.unwrap_or(8),
        limit: args
            .limit
            .map_or_else(RateLimiter::unlimited, RateLimiter::new),
        part_path: Some(part.clone()),
        ..DownloadOptions::default()
    };
    let handle = engine.start(DownloadRequest {
        source,
        dest: dest.clone(),
        options,
        resume: resume_state,
        probe: Some(probe),
    });

    let tty = std::io::stderr().is_terminal();
    let mut meter = SpeedMeter::new();
    let mut last_draw = Instant::now() - Duration::from_secs(10);
    let mut last_save = Instant::now();
    let mut paused_by_user = false;

    while !handle.is_finished() {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                if paused_by_user {
                    // Second Ctrl-C: don't wait for connections to wind down.
                    if let Some(state) = handle.resume_state() {
                        resume::save(&state_path, &state)?;
                    }
                    eprintln!("Stopped immediately. Progress saved; run the same command to resume.");
                    std::process::exit(130);
                }
                paused_by_user = true;
                handle.pause();
                if tty { eprintln!(); }
                eprintln!("Pausing… (press Ctrl-C again to stop immediately)");
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        let now = Instant::now();
        let progress = handle.progress();
        let speed = meter.sample(now, progress.downloaded);
        let draw_every = if tty {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(5)
        };
        if !paused_by_user && now.duration_since(last_draw) >= draw_every {
            ui::draw(&progress, speed, meter.eta_secs(&progress), tty);
            last_draw = now;
        }
        // Save progress every few seconds, so a crash or power cut loses little.
        if now.duration_since(last_save) >= Duration::from_secs(3) {
            if let Some(state) = handle.resume_state() {
                resume::save(&state_path, &state)?;
            }
            last_save = now;
        }
    }

    match handle.wait().await {
        Ok(Outcome::Completed { path, bytes }) => {
            resume::clear(&state_path);
            if tty {
                eprintln!();
            }
            eprintln!("Saved {} ({})", path.display(), ui::bytes(bytes));
            Ok(())
        }
        Ok(Outcome::Paused(Some(state))) => {
            resume::save(&state_path, &state)?;
            eprintln!(
                "Paused at {} of {}. Run the same command again to resume.",
                ui::bytes(state.downloaded()),
                ui::bytes(state.total)
            );
            Ok(())
        }
        Ok(Outcome::Paused(None)) => {
            eprintln!("Stopped. This server can't resume, so the next run starts over.");
            Ok(())
        }
        Err(e) => {
            if tty {
                eprintln!();
            }
            // Keep whatever we have, so a retry can resume.
            if let Some(state) = handle_state_after_error(&state_path) {
                eprintln!(
                    "Progress kept ({}). Run the same command to retry.",
                    ui::bytes(state)
                );
            }
            Err(e.into())
        }
    }
}

/// After a failure the last periodic save is still on disk; report it.
fn handle_state_after_error(state_path: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(state_path).ok()?;
    let state: allmedia_engine::ResumeState = serde_json::from_str(&text).ok()?;
    Some(state.downloaded())
}

/// Where to save: `--output` as given, otherwise the server's filename in
/// `--dir` (or the current folder). A name that's already taken gets a
/// ` (1)`, ` (2)`, … suffix, unless we're resuming that same download.
fn destination(args: &GetArgs, probe: &ProbeInfo) -> Result<PathBuf> {
    if let Some(out) = &args.output {
        return Ok(out.clone());
    }
    let dir = match &args.dir {
        Some(d) => d.clone(),
        None => std::env::current_dir()?,
    };
    let base = dir.join(&probe.filename);
    if !base.exists() || resume::part_path(&base).exists() {
        return Ok(base);
    }
    let (stem, ext) = match probe.filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_owned(), format!(".{e}")),
        _ => (probe.filename.clone(), String::new()),
    };
    for n in 1.. {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() || resume::part_path(&candidate).exists() {
            return Ok(candidate);
        }
    }
    unreachable!("ran out of numbered filenames")
}
