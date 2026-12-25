//! How numbers are written: sizes, speeds, percentages, times and counts.
//! One place, so the same value reads the same everywhere in the window.
//!
//! A value and its unit are separated by one ordinary space. The cells that
//! show them do not wrap, so the two never part.

const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
const STEP: f64 = 1024.0;

/// A size in units of 1024: whole numbers under 1 KB, three significant
/// digits from there up. `512 B`, `1.50 KB`, `23.8 MB`, `700 MB`, `1.42 GB`.
pub(crate) fn size(bytes: u64) -> String {
    let (value, unit) = scaled(bytes);
    if unit == 0 {
        return format!("{bytes} B");
    }
    format!("{} {}", three_digits(value), UNITS[unit])
}

/// `bytes` as a value below 1024 and the index of its unit. A value that
/// would round up to 1024 moves to the next unit, so "1024 KB" is never
/// written.
fn scaled(bytes: u64) -> (f64, usize) {
    let mut value = bytes as f64;
    let mut unit = 0;
    while unit < UNITS.len() - 1 && value.round() >= STEP {
        value /= STEP;
        unit += 1;
    }
    (value, unit)
}

/// Three significant digits: `1.50`, `23.8`, `700`. From 1000 to 1023 a
/// whole number has four.
fn three_digits(value: f64) -> String {
    // The thresholds are where rounding to the shorter form carries over:
    // 9.996 is "10.0", not "10.00".
    if value < 9.995 {
        format!("{value:.2}")
    } else if value < 99.95 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    }
}

/// A size per second: `2.86 MB/s`, `310 KB/s`.
pub(crate) fn speed(bytes_per_sec: u64) -> String {
    format!("{}/s", size(bytes_per_sec))
}

/// A speed as its value and its unit, for the meter, which sets them in two
/// sizes: (`5.38`, `MB/s`).
pub(crate) fn speed_parts(bytes_per_sec: u64) -> (String, String) {
    let (value, unit) = scaled(bytes_per_sec);
    let value = if unit == 0 {
        bytes_per_sec.to_string()
    } else {
        three_digits(value)
    };
    (value, format!("{}/s", UNITS[unit]))
}

/// Progress in bytes, each side with its own unit: `584 MB of 1.42 GB`.
pub(crate) fn of_total(done: u64, total: u64) -> String {
    format!("{} of {}", size(done), size(total))
}

/// A whole percentage with no space, for a download that is not complete
/// yet: `41%`. `<1%` when something has arrived but less than one percent,
/// and `99%` at most, even with every byte in: until the file is closed and
/// in its place the download is not complete.
pub(crate) fn percent(done: u64, total: u64) -> String {
    if done >= total {
        return "99%".to_owned();
    }
    match u128::from(done) * 100 / u128::from(total) {
        0 if done > 0 => "<1%".to_owned(),
        whole => format!("{whole}%"),
    }
}

/// The percentage of a download that is complete.
pub(crate) const PERCENT_COMPLETE: &str = "100%";

/// The percentage of a download that has nothing on disk, whatever its size.
pub(crate) const PERCENT_NONE: &str = "0%";

/// A length of time in two units at most, the second padded to two digits:
/// `45s`, `4m 52s`, `1h 02m`, `2d 03h`.
pub(crate) fn duration(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        format!("{d}d {h:02}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// Time left, as a row writes it: `4m 52s left`.
pub(crate) fn time_left(secs: u64) -> String {
    format!("{} left", duration(secs))
}

/// A whole number with a comma between thousands: `1,204`.
pub(crate) fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A count with its noun, singular or plural: `1 item`, `1,204 items`.
pub(crate) fn items(n: usize) -> String {
    let noun = if n == 1 { "item" } else { "items" };
    format!("{} {noun}", count(n))
}

/// What stands for the parts left out of a link or a path.
const LEFT_OUT: &str = "…";

/// A link or a path with its middle left out, for a place that has no room
/// for all of it. The cut is made in the string, so the end that tells one
/// from another is never lost to an ellipsis at the edge.
///
/// A link loses its scheme and a leading `www.`, and keeps its host and its
/// last path part: `releases.ubuntu.com/…/ubuntu-26.04-desktop-amd64.iso`.
/// A path keeps its first part and its last two: `~/…/Videos/Saved`. With
/// nothing between those to leave out, nothing is left out.
pub(crate) fn middle(text: &str) -> String {
    // A magnet link has no host and no path to keep.
    if text.starts_with("magnet:") {
        return text.to_owned();
    }
    match link_without_scheme(text) {
        Some(link) => middle_of_link(link),
        None => middle_of_path(text),
    }
}

/// What follows `scheme://`, if the text starts with a scheme.
fn link_without_scheme(text: &str) -> Option<&str> {
    let (scheme, rest) = text.split_once("://")?;
    let is_scheme = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    is_scheme.then_some(rest)
}

/// The host a link leads to, as a row names it: without the scheme, a
/// leading `www.`, a user name or a port. A magnet link has none.
pub(crate) fn host(link: &str) -> Option<String> {
    let rest = link_without_scheme(link.trim())?;
    let authority = rest.split(['/', '?', '#', '\\']).next()?;
    // A name and a password may stand before the host; they are never shown.
    let host = authority.rsplit('@').next()?;
    let host = if host.starts_with('[') {
        // An IPv6 address has colons of its own.
        host.split_inclusive(']').next()?
    } else {
        host.split(':').next()?
    };
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    (!host.is_empty()).then(|| host.to_owned())
}

fn middle_of_link(link: &str) -> String {
    let link = link.strip_prefix("www.").unwrap_or(link);
    // A query and a fragment are not parts of the path.
    let path = link.split(['?', '#']).next().unwrap_or(link);
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    match parts.as_slice() {
        [host, _, .., last] => format!("{host}/{LEFT_OUT}/{last}"),
        _ => link.to_owned(),
    }
}

fn middle_of_path(path: &str) -> String {
    // Windows writes its paths with the other stroke.
    let stroke = if path.contains('/') { '/' } else { '\\' };
    let root_len = path.len() - path.trim_start_matches(stroke).len();
    let (root, rest) = path.split_at(root_len);
    let parts: Vec<&str> = rest.split(stroke).filter(|part| !part.is_empty()).collect();
    match parts.as_slice() {
        [first, _, .., parent, last] => {
            format!("{root}{first}{stroke}{LEFT_OUT}{stroke}{parent}{stroke}{last}")
        }
        _ => path.to_owned(),
    }
}

/// The least a speed graph's scale may be: under it, noise would look like
/// activity.
pub(crate) const GRAPH_FLOOR: u64 = 100 * 1024;

/// The scale of a speed graph for its largest sample: the next 1, 2 or 5
/// times a power of ten in the unit the sample is shown in, and never under
/// `floor`, so noise does not look like activity.
pub(crate) fn graph_ceiling(largest: u64, floor: u64) -> u64 {
    let largest = largest.max(floor).max(1);
    let (value, unit) = scaled(largest);
    let mut step = 1.0;
    while step * 10.0 < value {
        step *= 10.0;
    }
    let nice = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|m| m * step)
        .find(|&n| n >= value)
        .unwrap_or(step * 10.0);
    (nice * STEP.powi(unit as i32)).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;

    #[test]
    fn sizes_under_one_kilobyte_are_whole_bytes() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1023), "1023 B");
    }

    #[test]
    fn a_host_is_the_name_alone() {
        let named = |link| host(link).expect("a host");
        assert_eq!(named("https://example.com/a/file.zip"), "example.com");
        assert_eq!(named("https://www.Example.com?x=1#y"), "example.com");
        assert_eq!(named(" http://127.0.0.1:8080/a "), "127.0.0.1");
        assert_eq!(named("http://[::1]:8080/a"), "[::1]");
        assert_eq!(named("ftp://example.org"), "example.org");
        // A password in a link is never put on screen.
        assert_eq!(named("https://me:secret@example.com/a"), "example.com");
        // An @ in the path is not a user name.
        assert_eq!(named("https://example.com/@me/1"), "example.com");
    }

    #[test]
    fn what_has_no_host_names_none() {
        for link in ["magnet:?xt=urn:btih:abc", "example.com/a", "", "https://"] {
            assert_eq!(host(link), None, "{link}");
        }
    }

    #[test]
    fn sizes_have_three_significant_digits() {
        assert_eq!(size(KB), "1.00 KB");
        assert_eq!(size(1536), "1.50 KB");
        assert_eq!(size(23 * MB + 819 * KB), "23.8 MB");
        assert_eq!(size(700 * MB), "700 MB");
        assert_eq!(size(GB + 430 * MB), "1.42 GB");
        assert_eq!(size(5 * TB + 512 * GB), "5.50 TB");
    }

    #[test]
    fn rounding_carries_into_the_next_form_and_the_next_unit() {
        // 9.999 KB is "10.0 KB", not "10.00 KB".
        assert_eq!(size(10 * KB - 1), "10.0 KB");
        // 99.99 MB is "100 MB", not "100.0 MB".
        assert_eq!(size(100 * MB - 10 * KB), "100 MB");
        // From 1000 to 1023 of a unit the whole number has four digits.
        assert_eq!(size(1010 * KB), "1010 KB");
        // 1023.9 KB is "1.00 MB", not "1024 KB".
        assert_eq!(size(MB - 100), "1.00 MB");
        // The largest unit keeps counting.
        assert_eq!(size(2048 * TB), "2048 TB");
    }

    #[test]
    fn one_ordinary_space_stands_before_the_unit() {
        for (text, unit) in [
            (size(512), "B"),
            (size(3 * GB), "GB"),
            (speed(2 * MB), "MB/s"),
            (time_left(45), "left"),
            (items(1204), "items"),
        ] {
            let (value, found) = text.rsplit_once(' ').expect("a space");
            assert_eq!(found, unit, "{text:?}");
            assert!(!value.ends_with(' '), "{text:?} has two spaces");
        }
        // A percentage has none.
        assert!(!percent(1, 3).contains(' '));
    }

    #[test]
    fn speeds_are_sizes_per_second() {
        assert_eq!(speed(0), "0 B/s");
        assert_eq!(speed(310 * KB), "310 KB/s");
        assert_eq!(speed(2 * MB + 880 * KB), "2.86 MB/s");
    }

    #[test]
    fn progress_in_bytes_gives_each_side_its_unit() {
        assert_eq!(of_total(584 * MB, GB + 430 * MB), "584 MB of 1.42 GB");
        assert_eq!(of_total(0, 300 * KB), "0 B of 300 KB");
    }

    #[test]
    fn percentages_are_whole_and_never_early() {
        assert_eq!(percent(0, 1000), "0%");
        assert_eq!(percent(1, 1000), "<1%");
        assert_eq!(percent(9, 1000), "<1%");
        assert_eq!(percent(10, 1000), "1%");
        assert_eq!(percent(415, 1000), "41%");
        // 99.6% is still 99%: 100% means complete.
        assert_eq!(percent(996, 1000), "99%");
        assert_eq!(percent(999, 1000), "99%");
        // Every byte in is not complete yet: the file is still to be closed.
        assert_eq!(percent(1000, 1000), "99%");
        assert_eq!(percent(1001, 1000), "99%");
        // An empty file has every byte too, and huge sizes do not overflow.
        assert_eq!(percent(0, 0), "99%");
        assert_eq!(percent(u64::MAX / 2, u64::MAX), "49%");
        assert_eq!(percent(u64::MAX - 1, u64::MAX), "99%");
        assert_eq!(PERCENT_COMPLETE, "100%");
    }

    #[test]
    fn times_have_two_units_and_a_padded_second() {
        assert_eq!(duration(0), "0s");
        assert_eq!(duration(45), "45s");
        assert_eq!(duration(65), "1m 05s");
        assert_eq!(duration(4 * 60 + 52), "4m 52s");
        assert_eq!(duration(3600 + 2 * 60 + 59), "1h 02m");
        assert_eq!(duration(2 * 86_400 + 3 * 3600 + 59 * 60), "2d 03h");
    }

    #[test]
    fn time_left_ends_in_the_word() {
        assert_eq!(time_left(45), "45s left");
        assert_eq!(time_left(4 * 60 + 52), "4m 52s left");
        assert_eq!(time_left(3600 + 120), "1h 02m left");
        assert_eq!(time_left(2 * 86_400 + 3 * 3600), "2d 03h left");
    }

    #[test]
    fn counts_separate_thousands() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1000), "1,000");
        assert_eq!(count(1204), "1,204");
        assert_eq!(count(1_234_567), "1,234,567");
    }

    #[test]
    fn items_are_singular_or_plural() {
        assert_eq!(items(0), "0 items");
        assert_eq!(items(1), "1 item");
        assert_eq!(items(8), "8 items");
        assert_eq!(items(1204), "1,204 items");
    }

    #[test]
    fn a_long_path_keeps_its_first_part_and_its_last_two() {
        assert_eq!(
            middle("~/dev/allmediadownloader/.worktrees/slot-3/target/review/dl"),
            "~/…/review/dl"
        );
        assert_eq!(
            middle("/Volumes/Media/Library/Application Support/Saved/Videos"),
            "/Volumes/…/Saved/Videos"
        );
        assert_eq!(middle("~/Movies/2026/Saved/"), "~/…/2026/Saved");
        assert_eq!(
            middle("C:\\Users\\ama\\Videos\\Saved\\2026"),
            "C:\\…\\Saved\\2026"
        );
        // A network share keeps both strokes of its root.
        assert_eq!(
            middle("\\\\nas\\media\\films\\2026\\saved"),
            "\\\\nas\\…\\2026\\saved"
        );
    }

    #[test]
    fn a_path_with_nothing_to_leave_out_is_whole() {
        for path in [
            "~",
            "~/Downloads",
            "/mnt/disk/Downloads",
            "C:\\Users\\ama",
            "Downloads",
            "",
        ] {
            assert_eq!(middle(path), path);
        }
    }

    #[test]
    fn a_long_link_keeps_its_host_and_its_last_part() {
        assert_eq!(
            middle("https://releases.ubuntu.com/26.04/desktop/ubuntu-26.04-desktop-amd64.iso"),
            "releases.ubuntu.com/…/ubuntu-26.04-desktop-amd64.iso"
        );
        // What follows the path is not a part of it.
        assert_eq!(
            middle("https://www.example.com/a/b/file.zip?token=1&x=/y/z#top"),
            "example.com/…/file.zip"
        );
    }

    #[test]
    fn a_short_link_only_loses_its_scheme_and_www() {
        assert_eq!(
            middle("https://www.example.com/file.zip"),
            "example.com/file.zip"
        );
        assert_eq!(middle("http://example.com"), "example.com");
        assert_eq!(
            middle("https://example.com/file.zip?token=1"),
            "example.com/file.zip?token=1"
        );
    }

    #[test]
    fn a_magnet_link_is_left_alone() {
        let magnet = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&tr=udp://tracker.example/a/b/announce";
        assert_eq!(middle(magnet), magnet);
    }

    #[test]
    fn the_meter_gets_value_and_unit_apart() {
        let pair = |n| {
            let (value, unit) = speed_parts(n);
            format!("{value}|{unit}")
        };
        assert_eq!(pair(5 * MB + 389 * KB), "5.38|MB/s");
        assert_eq!(pair(310 * KB), "310|KB/s");
        assert_eq!(pair(900), "900|B/s");
        // The two parts are the speed.
        for n in [900, 310 * KB, 5 * MB + 389 * KB, 3 * GB] {
            let (value, unit) = speed_parts(n);
            assert_eq!(speed(n), format!("{value} {unit}"));
        }
    }

    #[test]
    fn the_graph_scale_is_one_two_or_five_times_a_power_of_ten() {
        let floor = 100 * KB;
        // Nothing, or noise, still scales to the floor.
        assert_eq!(graph_ceiling(0, floor), 100 * KB);
        assert_eq!(graph_ceiling(3 * KB, floor), 100 * KB);
        assert_eq!(graph_ceiling(100 * KB, floor), 100 * KB);
        assert_eq!(graph_ceiling(101 * KB, floor), 200 * KB);
        assert_eq!(graph_ceiling(310 * KB, floor), 500 * KB);
        assert_eq!(graph_ceiling(700 * KB, floor), 1000 * KB);
        assert_eq!(graph_ceiling(MB + 1, floor), 2 * MB);
        assert_eq!(graph_ceiling(5 * MB + 389 * KB, floor), 10 * MB);
        assert_eq!(graph_ceiling(62 * MB, floor), 100 * MB);
        // The scale is never under the largest sample.
        for n in [1, 999, 4097, 123_456_789, 9 * GB] {
            assert!(graph_ceiling(n, floor) >= n);
        }
    }
}
