//! Percent-encoding of the values in a magnet link.

use std::fmt::{self, Write};

/// Decodes `%XX` escapes.
///
/// A `%` that is not followed by two hex digits is kept as it is. With
/// `plus_is_space`, a `+` is a space, as web forms write it. Bytes that do
/// not make UTF-8 once decoded become U+FFFD.
pub(crate) fn decode(text: &str, plus_is_space: bool) -> String {
    match String::from_utf8(decode_bytes(text, plus_is_space)) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    }
}

/// [`decode`] for what need not be text.
pub(crate) fn decode_bytes(text: &str, plus_is_space: bool) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        index += 1;
        let escaped = match (byte, bytes.get(index), bytes.get(index + 1)) {
            (b'%', Some(&high), Some(&low)) => hex_digit(high).zip(hex_digit(low)),
            _ => None,
        };
        match escaped {
            Some((high, low)) => {
                out.push(high << 4 | low);
                index += 2;
            }
            None if byte == b'+' && plus_is_space => out.push(b' '),
            None => out.push(byte),
        }
    }
    out
}

/// The value of a hex digit in either case.
pub(crate) fn hex_digit(character: u8) -> Option<u8> {
    match character {
        b'0'..=b'9' => Some(character - b'0'),
        b'a'..=b'f' => Some(character - b'a' + 10),
        b'A'..=b'F' => Some(character - b'A' + 10),
        _ => None,
    }
}

/// Writes `text` with every byte escaped as `%XX` except letters, digits,
/// `-`, `.`, `_`, `~` and the bytes in `keep`.
///
/// Whatever `keep` holds, [`decode`] gives `text` back, as long as `keep`
/// has neither `%` nor, where a plus means a space, `+`.
pub(crate) fn encode(out: &mut impl Write, text: &str, keep: &[u8]) -> fmt::Result {
    encode_bytes(out, text.as_bytes(), keep)
}

/// [`encode`] for bytes that need not be text, such as an info-hash on its
/// way into a tracker link: every byte is judged on its own.
pub(crate) fn encode_bytes(out: &mut impl Write, bytes: &[u8], keep: &[u8]) -> fmt::Result {
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) || keep.contains(&byte) {
            out.write_char(char::from(byte))?;
        } else {
            write!(out, "%{byte:02X}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(text: &str, keep: &[u8]) -> String {
        let mut out = String::new();
        encode(&mut out, text, keep).unwrap();
        out
    }

    #[test]
    fn escapes_are_decoded() {
        assert_eq!(decode("a%20b", false), "a b");
        assert_eq!(decode("%41%42%43", false), "ABC");
        assert_eq!(
            decode("udp%3A%2F%2Ft.example%3a80", false),
            "udp://t.example:80"
        );
        assert_eq!(decode("caf%C3%A9", false), "café");
        assert_eq!(decode("%E6%96%87%E4%BB%B6", false), "文件");
        assert_eq!(decode("", false), "");
        assert_eq!(decode("plain", false), "plain");
    }

    #[test]
    fn broken_escapes_are_kept() {
        assert_eq!(decode("100%", false), "100%");
        assert_eq!(decode("%", false), "%");
        assert_eq!(decode("%4", false), "%4");
        assert_eq!(decode("%zz", false), "%zz");
        assert_eq!(decode("%4g%41", false), "%4gA");
        assert_eq!(decode("%%41", false), "%A");
        // A wide character after the percent sign must not split.
        assert_eq!(decode("%é1", false), "%é1");
    }

    #[test]
    fn a_plus_is_a_space_only_when_asked() {
        assert_eq!(decode("a+b", true), "a b");
        assert_eq!(decode("a+b", false), "a+b");
        // An escaped plus is always a plus.
        assert_eq!(decode("a%2Bb", true), "a+b");
        assert_eq!(decode("a%2Bb", false), "a+b");
    }

    #[test]
    fn bytes_that_are_not_utf8_become_replacement_characters() {
        assert_eq!(decode("caf%E9", false), "caf\u{fffd}");
        assert_eq!(decode("%FF%FE", false), "\u{fffd}\u{fffd}");
    }

    #[test]
    fn everything_but_unreserved_characters_is_escaped() {
        assert_eq!(encoded("AZaz09-._~", b""), "AZaz09-._~");
        assert_eq!(encoded("a b", b""), "a%20b");
        assert_eq!(encoded("a+b&c=d%#?", b""), "a%2Bb%26c%3Dd%25%23%3F");
        assert_eq!(
            encoded("udp://t.example:80/a", b""),
            "udp%3A%2F%2Ft.example%3A80%2Fa"
        );
        assert_eq!(encoded("café", b""), "caf%C3%A9");
        assert_eq!(encoded("\0\n", b""), "%00%0A");
    }

    #[test]
    fn bytes_that_are_not_text_are_escaped_one_by_one() {
        let mut out = String::new();
        encode_bytes(&mut out, &[0x00, b'a', 0x7f, 0x80, 0xff, b'~', b' '], b"").unwrap();
        assert_eq!(out, "%00a%7F%80%FF~%20");
    }

    #[test]
    fn kept_bytes_are_not_escaped() {
        assert_eq!(encoded("[::1]:6881", b":[]"), "[::1]:6881");
        assert_eq!(encoded("urn:btmh:12 20", b":"), "urn:btmh:12%2020");
    }

    #[test]
    fn decoding_undoes_encoding() {
        for text in [
            "",
            "plain",
            "a b+c%d&e=f",
            "100%",
            "%41",
            "café 文件 \u{1f600}",
            "\0\u{7f}",
        ] {
            for keep in [&b""[..], b":", b":[]/"] {
                assert_eq!(decode(&encoded(text, keep), false), text);
                assert_eq!(decode(&encoded(text, keep), true), text);
            }
        }
    }
}
