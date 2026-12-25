//! ISO 8601 durations, the way a manifest writes its times: `PT1H2M3.5S`.

use std::time::Duration;

/// Reads a duration. `None` when it is malformed, and when it counts years
/// or months: how long those are depends on the calendar.
///
/// Digits past the nanosecond are cut.
pub(crate) fn parse(text: &str) -> Option<Duration> {
    let rest = text.strip_prefix('P')?;
    let (date, time) = match rest.split_once('T') {
        Some((date, time)) if !time.is_empty() => (date, time),
        Some(_) => return None,
        None if rest.is_empty() => return None,
        None => (rest, ""),
    };
    let [years, months, days] = parts(date, ['Y', 'M', 'D'])?;
    if whole(years)? != 0 || whole(months)? != 0 {
        return None;
    }
    let [hours, minutes, seconds] = parts(time, ['H', 'M', 'S'])?;
    let (seconds, nanos) = match seconds.split_once('.') {
        Some((seconds, fraction)) => (whole(seconds)?, nanoseconds(fraction)?),
        None => (whole(seconds)?, 0),
    };
    let hours = whole(days)?.checked_mul(24)?.checked_add(whole(hours)?)?;
    let minutes = hours.checked_mul(60)?.checked_add(whole(minutes)?)?;
    let seconds = minutes.checked_mul(60)?.checked_add(seconds)?;
    Some(Duration::new(seconds, nanos))
}

/// Splits `1H2M3S` at its unit letters, which must come in order. A part
/// that is not written is "0".
fn parts(text: &str, units: [char; 3]) -> Option<[&str; 3]> {
    let mut rest = text;
    let parts = units.map(|unit| match rest.split_once(unit) {
        Some((value, after)) => {
            rest = after;
            value
        }
        None => "0",
    });
    rest.is_empty().then_some(parts)
}

fn whole(digits: &str) -> Option<u64> {
    // `parse` alone would also take a sign.
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn nanoseconds(fraction: &str) -> Option<u32> {
    if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let digits = fraction.bytes().map(|byte| u32::from(byte - b'0'));
    Some(
        digits
            .chain(std::iter::repeat(0))
            .take(9)
            .fold(0, |total, digit| total * 10 + digit),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_manifests_write() {
        for (text, seconds, nanos) in [
            ("PT634.566S", 634, 566_000_000),
            ("PT0H9M56.46S", 596, 460_000_000),
            ("PT1H", 3600, 0),
            ("PT90M", 5400, 0),
            ("PT0S", 0, 0),
            ("P0Y0M0DT0H3M30.000S", 210, 0),
            ("P1DT1S", 86_401, 0),
            ("P2D", 172_800, 0),
            ("PT0.0000000019S", 0, 1),
        ] {
            assert_eq!(parse(text), Some(Duration::new(seconds, nanos)), "{text}");
        }
    }

    #[test]
    fn what_is_not_a_fixed_duration() {
        for text in [
            "",
            "P",
            "PT",
            "P1DT",
            "T1S",
            "1S",
            "PT1",
            "PTS",
            "PT1S2M",
            "PT1M1M",
            "PT-1S",
            "-PT1S",
            "PT+1S",
            "PT1.S",
            "PT.5S",
            "PT1.5M",
            "PT1,5S",
            "PT1.5.5S",
            "P1Y",
            "P1M",
            "P1S",
            "PT1S ",
            "pt1s",
            "PT99999999999999999999S",
            "PT9999999999999999999H",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }
}
