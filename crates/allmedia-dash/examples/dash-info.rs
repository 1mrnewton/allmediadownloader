//! Prints what a manifest file holds: the qualities of each period, how many
//! segments each has, and where the first and the last of them are.
//!
//! ```text
//! cargo run -p allmedia-dash --example dash-info -- <manifest file> <address>
//! ```
//!
//! The address is where the manifest was fetched from; relative links in it
//! are resolved against that.

use std::process::ExitCode;

use allmedia_dash::{
    AdaptationSet, Addressing, ByteRange, Manifest, Protection, Representation, Segment, Url, parse,
};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [path, address] = arguments.as_slice() else {
        eprintln!("usage: dash-info <manifest file> <address>");
        return ExitCode::from(2);
    };
    match run(path, address) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("dash-info: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(path: &str, address: &str) -> Result<(), String> {
    let address = Url::parse(address).map_err(|error| format!("{address}: {error}"))?;
    let bytes = std::fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let manifest = parse(&text, &address).map_err(|error| format!("{path}: {error}"))?;
    print_manifest(&manifest);
    Ok(())
}

/// "1 segment", "4 segments".
fn count(number: u64, what: &str) -> String {
    format!("{number} {what}{}", if number == 1 { "" } else { "s" })
}

fn protection(protection: &Protection) -> String {
    match protection {
        Protection::Clear => "clear".to_owned(),
        Protection::Drm(system) => format!("DRM ({system}), cannot be downloaded"),
    }
}

fn print_manifest(manifest: &Manifest) {
    println!("DASH manifest");
    println!(
        "  state        {}",
        if manifest.is_live() {
            "live"
        } else {
            "recorded"
        }
    );
    if let Some(duration) = manifest.duration {
        println!("  duration     {:.3} s", duration.as_secs_f64());
    }
    println!("  protection   {}", protection(&manifest.protection()));

    for (index, period) in manifest.periods.iter().enumerate() {
        let mut line = format!("\nPeriod {}", index + 1);
        if let Some(start) = period.start {
            line.push_str(&format!("  from {:.3} s", start.as_secs_f64()));
        }
        if let Some(duration) = period.duration {
            line.push_str(&format!("  for {:.3} s", duration.as_secs_f64()));
        }
        println!("{line}");
        for set in &period.adaptation_sets {
            print_set(set);
        }
    }
}

fn print_set(set: &AdaptationSet) {
    let mut line = format!(
        "  {}",
        set.content_type
            .as_ref()
            .map_or("unknown content".to_owned(), ToString::to_string)
    );
    if let Some(language) = &set.language {
        line.push_str(&format!(" [{language}]"));
    }
    if let Some(label) = &set.label {
        line.push_str(&format!(" \"{label}\""));
    }
    if !set.roles.is_empty() {
        line.push_str(&format!(" ({})", set.roles.join(", ")));
    }
    if set.trick_mode {
        line.push_str(" key frames only");
    }
    println!("{line}");
    for representation in &set.representations {
        print_representation(representation);
    }
}

fn print_representation(representation: &Representation) {
    let mut facts = Vec::new();
    if let (Some(width), Some(height)) = (representation.width, representation.height) {
        facts.push(format!("{width}x{height}"));
    }
    if let Some(rate) = representation.frame_rate {
        facts.push(format!("{rate} fps"));
    }
    if let Some(rate) = representation.audio_sampling_rate {
        facts.push(format!("{rate} Hz"));
    }
    if let Some(channels) = representation.channels {
        facts.push(count(channels.into(), "channel"));
    }
    if let Some(bandwidth) = representation.bandwidth {
        facts.push(format!("{} kbit/s", bandwidth / 1000));
    }
    if !representation.codecs.is_empty() {
        facts.push(representation.codecs.join(" + "));
    }
    if representation.protection.is_drm() {
        facts.push(protection(&representation.protection));
    }
    println!(
        "    {:<8} {}",
        representation.id.as_deref().unwrap_or("(no id)"),
        facts.join(", ")
    );
    print_segments(representation);
}

fn print_segments(representation: &Representation) {
    let segments = match representation.segments() {
        Ok(segments) => segments,
        Err(error) => return println!("      {error}"),
    };
    let (kind, index) = match &representation.addressing {
        Addressing::SingleFile(_) => ("one file", None),
        Addressing::SegmentBase(base) => ("one file", base.index_range),
        Addressing::SegmentList(_) => ("a list", None),
        Addressing::SegmentTemplate(_) => ("a template", None),
    };
    println!("      {}, {kind}", count(segments.len() as u64, "segment"));
    if let Some(index) = index {
        println!("      index  {}", bytes(index));
    }
    if let Some(section) = segments.initialization() {
        println!("      init   {}{}", section.url, part(section.byte_range));
    }
    let many = segments.len() > 1;
    let mut segments = segments;
    if let Some(first) = segments.next() {
        print_segment("first", first);
    }
    if many && let Some(last) = segments.last() {
        print_segment("last ", last);
    }
}

fn print_segment(which: &str, segment: Result<Segment, allmedia_dash::DashError>) {
    match segment {
        Ok(segment) => println!("      {which}  {}{}", segment.url, part(segment.byte_range)),
        Err(error) => println!("      {which}  {error}"),
    }
}

fn bytes(range: ByteRange) -> String {
    format!("{} bytes at {}", range.length, range.offset)
}

/// The part of a file that is meant, for the end of a line. Nothing for a
/// whole file.
fn part(range: Option<ByteRange>) -> String {
    range.map_or(String::new(), |range| format!("  {}", bytes(range)))
}
