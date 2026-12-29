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
/// The plain one has no way to say that it is encoded, and servers encode it
/// all the same, like a link (`%C3%A9.zip`) or a mail header
/// (`=?UTF-8?B?w6kuemlw?=`). That is undone if all of it can be read. If not,
/// the name stays as it was written: `100%.zip` is one.
///
/// **A name is text, not a path.** It can say `../../x`, plainly or once it is
/// decoded, or hold characters that a disk refuses. Make it safe before
/// anything is saved under it.
pub fn disposition_names(header: &[u8]) -> Vec<String> {
    let header = text_of_name(header);
    let (mut extended, mut plain) = (None, None);
    for part in split_params(&header) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        // The last word: after `attachment` some servers leave out the `;`.
        let key = key.split_ascii_whitespace().next_back().unwrap_or("");
        let value = value.trim();
        if key.eq_ignore_ascii_case("filename*") {
            extended = extended.or_else(|| extended_name(value));
        } else if key.eq_ignore_ascii_case("filename") {
            plain = Some(decoded(unquote(value)));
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

/// What a plain `filename` means: the name without its encoding, if it has
/// one. Only one is undone. What comes out is the name, whatever it looks like.
fn decoded(name: String) -> String {
    without_encoded_words(&name)
        .or_else(|| without_escapes(&name))
        .unwrap_or(name)
}

/// Undoes the `%XX` of a name in UTF-8. `None` if there are none, or if one of
/// the `%` is none: then the others are no escapes either.
fn without_escapes(name: &str) -> Option<String> {
    let is_escape = |after: &str| {
        let digits = after.as_bytes().get(..2);
        digits.is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
    };
    if !name.contains('%') || !name.split('%').skip(1).all(is_escape) {
        return None;
    }
    let text = percent_decode_str(name).decode_utf8().ok()?;
    Some(text.into_owned())
}

/// Undoes the encoded words of mail headers (RFC 2047) in a name. `None` if it
/// has none, or if one of them can't be read.
///
/// The standard wants spaces around such a word. Servers put them right next
/// to other text (`=?UTF-8?B?w6k=?=.zip`), so that counts too.
fn without_encoded_words(name: &str) -> Option<String> {
    // Nothing behind this is a word, so that a header full of beginnings isn't
    // searched to its end for each of them.
    let last_close = name.rfind("?=")?;
    let mut out = String::new();
    // The words since the last text, as long as they are in one charset. They
    // are decoded together, since a character can be split between two.
    let mut words: Option<(&'static Encoding, Vec<u8>)> = None;
    // Where the last word ended, and where to look for the next one.
    let (mut end, mut from) = (0, 0);
    while let Some(at) = name[from..].find("=?").map(|at| from + at)
        && at < last_close
    {
        let Some(word) = EncodedWord::at_start_of(&name[at..]) else {
            from = at + 2;
            continue;
        };
        let charset = by_label(word.charset.as_bytes())?;
        let bytes = word.bytes()?;
        let between = &name[end..at];
        // Space between two words is only there to keep them apart.
        let is_next = words.is_some() && between.trim().is_empty();
        match &mut words {
            Some((last, held)) if is_next && *last == charset => held.extend(bytes),
            _ => {
                if let Some((charset, bytes)) = words.replace((charset, bytes)) {
                    out.push_str(&decode(charset, &bytes)?);
                }
                if !is_next {
                    out.push_str(between);
                }
            }
        }
        end = at + word.length;
        from = end;
    }
    let (charset, bytes) = words?;
    out.push_str(&decode(charset, &bytes)?);
    out.push_str(&name[end..]);
    Some(out)
}

/// `=?charset?B?base64?=` or `=?charset?Q?text?=`.
struct EncodedWord<'a> {
    charset: &'a str,
    is_base64: bool,
    text: &'a str,
    /// Of all of it, in bytes.
    length: usize,
}

impl<'a> EncodedWord<'a> {
    fn at_start_of(name: &'a str) -> Option<Self> {
        let (charset, rest) = name.strip_prefix("=?")?.split_once('?')?;
        let (encoding, rest) = rest.split_once('?')?;
        let is_base64 = encoding.eq_ignore_ascii_case("B");
        if !is_base64 && !encoding.eq_ignore_ascii_case("Q") {
            return None;
        }
        let (text, rest) = rest.split_once("?=")?;
        Some(Self {
            // A language may follow it: `UTF-8*en` (RFC 2231).
            charset: charset.split('*').next().unwrap_or(charset),
            is_base64,
            text,
            length: name.len() - rest.len(),
        })
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        if self.is_base64 {
            from_base64(self.text)
        } else {
            from_q(self.text)
        }
    }
}

/// Decodes base64, whose padding may be missing. `None` if `text` is anything
/// else.
fn from_base64(text: &str) -> Option<Vec<u8>> {
    let digits = text.trim_end_matches('=').as_bytes();
    if digits.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(digits.len() / 4 * 3 + 2);
    for four in digits.chunks(4) {
        let mut bits = 0u32;
        for digit in four {
            let value = match digit {
                b'A'..=b'Z' => digit - b'A',
                b'a'..=b'z' => digit - b'a' + 26,
                b'0'..=b'9' => digit - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            bits = bits << 6 | u32::from(value);
        }
        bits <<= 6 * (4 - four.len());
        // Two digits hold one whole byte, three hold two, four hold three.
        out.extend_from_slice(&bits.to_be_bytes()[1..four.len()]);
    }
    Some(out)
}

/// Decodes the `Q` encoding: `=XX` for a byte, `_` for a space. `None` if a
/// `=` is no escape.
fn from_q(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'_' => b' ',
            b'=' => {
                let mut digit = || char::from(bytes.next()?).to_digit(16);
                u8::try_from(digit()? << 4 | digit()?).ok()?
            }
            _ if byte.is_ascii() => byte,
            _ => return None,
        });
    }
    Some(out)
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
