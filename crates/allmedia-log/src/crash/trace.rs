//! A backtrace as a report has it: short, and with addresses that mean
//! something on another computer.
//!
//! A release build is stripped, and its frames have no names or wrong ones.
//! An address is all there is then. The system loads the app at another
//! place each time, so an address says nothing by itself: here it is counted
//! from a function of our own, which the maintainer finds in a build that
//! was not stripped.

/// Frames of the panic itself come first. The last of them has one of these
/// in its name.
const PANIC: [&str; 2] = ["rust_begin_unwind", "panicking::panic_with_hook"];

/// How far down [`PANIC`] is looked for.
const PANIC_FRAMES: usize = 25;

/// Rewrites the long form (`{:#}`) of a backtrace of the standard library.
/// That form is not promised to stay as it is: a line that cannot be read is
/// kept.
pub(super) fn compact(long: &str, origin: usize) -> String {
    let mut frames: Vec<(String, bool)> = Vec::new();
    let mut last = None;
    for line in long.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some((number, address, name)) = frame(line) {
            // Functions compiled into one another share an address.
            let from_origin = if last == Some(address) {
                String::new()
            } else {
                let sign = if address < origin { '-' } else { '+' };
                format!(" {sign}{:#x}", address.abs_diff(origin))
            };
            last = Some(address);
            let of_panic = PANIC.iter().any(|p| name.contains(p));
            frames.push((
                format!("{number}:{from_origin} {}\n", without_hashes(name)),
                of_panic,
            ));
        } else if let Some((text, _)) = frames.last_mut() {
            // The place in the source belongs to the frame above it.
            text.push_str(&format!("   {line}\n"));
        } else {
            frames.push((format!("{line}\n"), false));
        }
    }
    let skipped = frames
        .iter()
        .take(PANIC_FRAMES)
        .rposition(|(_, of_panic)| *of_panic)
        .map_or(0, |last| last + 1);
    frames.drain(..skipped);
    frames.into_iter().map(|(text, _)| text).collect()
}

/// `12: 0x1020f1a78 - name`.
fn frame(line: &str) -> Option<(&str, usize, &str)> {
    let (number, rest) = line.split_once(':')?;
    let (address, name) = rest.trim_start().split_once(" - ")?;
    let address = usize::from_str_radix(address.strip_prefix("0x")?, 16).ok()?;
    let is_number = number.bytes().all(|b| b.is_ascii_digit());
    is_number.then_some((number, address, name))
}

/// `std[d28d9deb04fda6f8]::panicking` without the hash of the crate.
fn without_hashes(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let hash = rest[1..].find(']').map(|len| &rest[1..=len]);
        match hash {
            Some(h) if (8..=16).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit()) => {
                rest = &rest[h.len() + 2..];
            }
            _ => {
                out.push('[');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use std::backtrace::Backtrace;

    use super::*;

    #[test]
    fn frames_are_short_and_counted_from_our_function() {
        let long = "\
   0:        0x102b02d04 - <std[d28d9deb04fda6f8]::backtrace::Backtrace>::create
   1:        0x102b0e2ac - std[d28d9deb04fda6f8]::panicking::panic_with_hook
   2:        0x102b00198 - __rustc[45371133cddedda4]::rust_begin_unwind
                               at /rustc/0ef1/library/std/src/panicking.rs:676:5
   3:        0x102b18534 - app[9df821b487f20e1c]::deep::<[u8; 4]>
                               at /src/main.rs:3:69
   4:        0x102b18534 - app[9df821b487f20e1c]::main
   5:        0x102b17000 - <unknown>
";
        assert_eq!(
            compact(long, 0x102b18000),
            "3: +0x534 app::deep::<[u8; 4]>\n   at /src/main.rs:3:69\n4: app::main\n5: -0x1000 <unknown>\n"
        );
    }

    #[test]
    fn a_stripped_build_keeps_its_addresses() {
        let long = "   0:        0x10243ed04 - __mh_execute_header\n   1:        0x102421a78 - __mh_execute_header\n";
        assert_eq!(
            compact(long, 0x102421a00),
            "0: +0x1d304 __mh_execute_header\n1: +0x78 __mh_execute_header\n"
        );
    }

    #[test]
    fn another_form_is_kept_as_it_is() {
        assert_eq!(
            compact("unsupported backtrace", 1),
            "unsupported backtrace\n"
        );
        assert_eq!(compact("", 1), "");
        assert_eq!(
            compact("0: main\n1: x: y - z\n", 1),
            "0: main\n   1: x: y - z\n"
        );
        assert_eq!(without_hashes("[a] [12345678 [é"), "[a] [12345678 [é");
    }

    /// If this fails after an update of Rust, [`compact`] has to learn the
    /// new form.
    #[test]
    fn the_form_of_this_rust_is_known() {
        let long = format!("{:#}", Backtrace::force_capture());
        let short = compact(&long, 0);
        let first = short.lines().next().unwrap();
        assert!(first.starts_with("0: +0x"), "{first}\n---\n{long}");
        // A release build is stripped, and has no names to find.
        if cfg!(debug_assertions) {
            assert!(short.contains("the_form_of_this_rust_is_known"), "{short}");
        }
        assert!(short.len() < long.len());
    }
}
