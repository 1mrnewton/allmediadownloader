//! Reads the `Content-Disposition` header (RFC 6266): whether what the server
//! sends is a file to save, and what it calls it.

use encoding_rs::{Encoding, WINDOWS_1252};
use percent_encoding::percent_decode_str;

use crate::charset::by_label;

/// Whether a `Content-Disposition` says that the reply is a file to save and
/// not something to show: its type is `attachment`, in any case. Some servers
/// leave out the `;` after it.
pub fn is_attachment(header: &[u8]) -> bool {
    header
        .trim_ascii()
        .split(|b| *b == b';' || b.is_ascii_whitespace())
        .next()
        .is_some_and(|kind| kind.eq_ignore_ascii_case(b"attachment"))
}

/// The names in a `Content-Disposition` header, the better one first: that of
/// `filename*`, which says what charset it is in, then that of the plain
/// `filename`. A name that says nothing (it is empty, or dots and spaces) is
/// left out.
///
/// They are what the server wrote and no more. One can hold a path
/// (`../../x`) or characters that a disk refuses, so make it safe before
/// anything is saved under it.
pub fn disposition_names(header: &[u8]) -> Vec<String> {
    let header = text_of_name(header);
    let (mut extended, mut plain) = (None, None);
    for part in split_params(&header) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key.eq_ignore_ascii_case("filename*") {
            extended = extended.or_else(|| extended_name(value));
        } else if key.eq_ignore_ascii_case("filename") {
            plain = Some(unquote(value));
        }
    }
    [extended, plain]
        .into_iter()
        .flatten()
        .filter(|name| says_something(name))
        .collect()
}

/// The text of a name that doesn't say what charset it is in: one in a header
/// or a link. It is UTF-8 or, on older servers, ISO-8859-1 (read as the web
/// reads it: as windows-1252, which has a few signs more). Text in the latter
/// is almost never valid UTF-8 by accident.
pub fn text_of_name(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => {
            let (text, _) = WINDOWS_1252.decode_without_bom_handling(bytes);
            text.into_owned()
        }
    }
}

/// `None` if the bytes mean nothing in this charset.
fn decode(charset: &'static Encoding, bytes: &[u8]) -> Option<String> {
    let text = charset.decode_without_bom_handling_and_without_replacement(bytes)?;
    Some(text.into_owned())
}

fn says_something(name: &str) -> bool {
    name.chars().any(|c| c != '.' && !c.is_whitespace())
}

/// The name in the value of a `filename*`: a charset, a language and the
/// percent-encoded name, with a `'` between them (RFC 8187). `None` if it is
/// anything else, or not in the charset it says.
fn extended_name(value: &str) -> Option<String> {
    // Quotes don't belong here, but some servers put them.
    let value = unquote(value);
    let mut parts = value.splitn(3, '\'');
    let (charset, _language, name) = (parts.next()?, parts.next()?, parts.next()?);
    let name: Vec<u8> = percent_decode_str(name).collect();
    decode(by_label(charset.as_bytes())?, &name)
}

/// Splits on `;` outside double quotes.
fn split_params(value: &str) -> Vec<&str> {
    let (parts, closed) = split_outside_quotes(value, |_| true);
    if closed {
        return parts;
    }
    // One quote too many, as in `"19" rack.pdf"; size=3`: a name with a quote
    // in it that is not escaped. The one that ends it has a `;` or nothing
    // behind it.
    split_outside_quotes(value, |rest| rest.is_empty() || rest.starts_with(';')).0
}

/// Splits on `;` outside double quotes, and says whether the last quotes were
/// closed. `closes` tells from the text behind a quote whether it can be a
/// closing one.
fn split_outside_quotes(value: &str, closes: impl Fn(&str) -> bool) -> (Vec<&str>, bool) {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in value.char_indices() {
        match c {
            '\\' if quoted && !escaped => {
                escaped = true;
                continue;
            }
            '"' if !escaped => quoted = !quoted || !closes(value[i + 1..].trim_start()),
            ';' if !quoted => {
                parts.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        escaped = false;
    }
    parts.push(&value[start..]);
    (parts, !quoted)
}

/// A value without the quotes around it, if it has them. The closing one may be
/// missing. Quotes in between are part of the value, even unescaped: some
/// servers put a title between two quotes as it is.
fn unquote(val: &str) -> String {
    let Some(inner) = val.strip_prefix('"') else {
        return val.to_owned();
    };
    let inner = inner.strip_suffix('"').unwrap_or(inner);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}
