//! Prints what a playlist file holds: the variants of a master playlist, or
//! the segments of a media playlist.
//!
//! ```text
//! cargo run -p allmedia-hls --example hls-info -- <playlist file> <base url>
//! ```
//!
//! The base URL is where the playlist was fetched from; relative links in
//! it are resolved against that.

use std::process::ExitCode;

use allmedia_hls::{
    Aes128, ByteRange, MasterPlaylist, MediaPlaylist, Playlist, Protection, Rendition, parse,
};
use url::Url;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [path, base] = arguments.as_slice() else {
        eprintln!("usage: hls-info <playlist file> <base url>");
        return ExitCode::from(2);
    };
    match run(path, base) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("hls-info: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(path: &str, base: &str) -> Result<(), String> {
    let base = Url::parse(base).map_err(|error| format!("{base}: {error}"))?;
    let bytes = std::fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    let text = String::from_utf8_lossy(&bytes);
    match parse(&text, &base).map_err(|error| format!("{path}: {error}"))? {
        Playlist::Master(master) => print_master(&master),
        Playlist::Media(media) => print_media(&media),
    }
    Ok(())
}

/// "1 segment", "4 segments".
fn count(number: usize, what: &str) -> String {
    format!("{number} {what}{}", if number == 1 { "" } else { "s" })
}

fn bytes(range: ByteRange) -> String {
    format!("{} bytes at {}", range.length, range.offset)
}

/// What it takes to read a segment or an initialization section, for the end
/// of its line: the key link and IV, the DRM system, or nothing when clear.
fn key_note(aes: Option<Aes128<'_>>, protection: &Protection) -> String {
    if let Some(aes) = aes {
        let iv: String = aes.iv.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("  key {}  iv {iv}", aes.key_uri)
    } else if let Protection::Drm(system) = protection {
        format!("  DRM ({system})")
    } else {
        String::new()
    }
}

fn protection(protection: &Protection) -> String {
    match protection {
        Protection::Clear => "clear".to_owned(),
        Protection::Aes128 => "AES-128 (ordinary encryption)".to_owned(),
        Protection::Drm(system) => format!("DRM ({system}), cannot be downloaded"),
    }
}

fn print_master(master: &MasterPlaylist) {
    println!("Master playlist");
    if let Some(version) = master.version {
        println!("  version      {version}");
    }
    println!("  protection   {}", protection(&master.protection()));

    println!("\n{}", count(master.variants.len(), "variant"));
    for (index, variant) in master.variants.iter().enumerate() {
        let mut facts = Vec::new();
        if let Some(resolution) = variant.resolution {
            facts.push(resolution.to_string());
        }
        if let Some(rate) = variant.frame_rate {
            facts.push(format!("{rate} fps"));
        }
        if let Some(bandwidth) = variant.bandwidth {
            facts.push(format!("{} kbit/s", bandwidth / 1000));
        }
        if !variant.codecs.is_empty() {
            facts.push(variant.codecs.join(" + "));
        }
        println!("  {:>2}  {}", index + 1, facts.join(", "));
        println!("      {}", variant.uri);

        let joined = master.renditions_for(variant);
        print_renditions("audio", &joined.audio);
        print_renditions("video", &joined.video);
        print_renditions("subtitles", &joined.subtitles);
        print_renditions("captions", &joined.closed_captions);
    }

    if !master.iframe_variants.is_empty() {
        let iframes = count(master.iframe_variants.len(), "I-frame variant");
        println!("\n{iframes} (key frames only)");
        for variant in &master.iframe_variants {
            println!("      {}", variant.uri);
        }
    }
}

fn print_renditions(label: &str, renditions: &[&Rendition]) {
    for rendition in renditions {
        let mut line = format!(
            "      {label}: {}",
            rendition.name.as_deref().unwrap_or("(no name)")
        );
        if let Some(language) = &rendition.language {
            line.push_str(&format!(" [{language}]"));
        }
        if rendition.default {
            line.push_str(" (default)");
        }
        if let Some(uri) = &rendition.uri {
            line.push_str(&format!("  {uri}"));
        }
        println!("{line}");
    }
}

fn print_media(media: &MediaPlaylist) {
    println!("Media playlist");
    if let Some(version) = media.version {
        println!("  version      {version}");
    }
    if let Some(seconds) = media.target_duration {
        println!("  target       {seconds} s");
    }
    println!(
        "  state        {}",
        if media.is_live() { "live" } else { "ended" }
    );
    println!("  duration     {:.3} s", media.total_duration());
    println!("  protection   {}", protection(&media.protection()));

    println!("\n{}", count(media.segments.len(), "segment"));
    let mut map_shown = None;
    for segment in &media.segments {
        // The map is printed where it starts to apply, with the key it is
        // itself encrypted with. That is the key in force at its tag, which
        // need not be the key of the segments under it.
        let map = segment.map.as_deref();
        if map != map_shown {
            if let Some(map) = map {
                let mut line = format!("  map  {}", map.uri);
                if let Some(range) = map.byte_range {
                    line.push_str(&format!("  {}", bytes(range)));
                }
                line.push_str(&key_note(map.aes128(), &map.protection()));
                // Said out loud where the segments around it are encrypted.
                if map.keys.is_empty() && media.protection() != Protection::Clear {
                    line.push_str("  not encrypted");
                }
                println!("{line}");
            }
            map_shown = map;
        }
        if segment.discontinuity {
            println!("  -- discontinuity --");
        }

        let mut line = format!(
            "  #{}  {:.3} s  {}",
            segment.sequence, segment.duration, segment.uri
        );
        if let Some(range) = segment.byte_range {
            line.push_str(&format!("  {}", bytes(range)));
        }
        line.push_str(&key_note(segment.aes128(), &segment.protection()));
        println!("{line}");
    }
}
