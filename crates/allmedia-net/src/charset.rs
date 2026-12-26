//! Which encoding a body is in, and the body as text.
//!
//! The order is the one of the HTML standard, so a page reads here as it does
//! in a browser: a byte order mark, the `Content-Type`, what the page says of
//! itself, and only then a guess.

use encoding_rs::{CoderResult, Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252, X_USER_DEFINED};
use reqwest::header::HeaderValue;

/// How far into a page its own word for its encoding is looked for. The HTML
/// standard wants it in there, and it bounds the work a hostile page can make.
const DECLARED_WITHIN: usize = 1024;

/// The body of a reply as text, given its `Content-Type`.
///
/// The encoding is the first of these that is known:
///
/// 1. a byte order mark (which is left out of the text);
/// 2. for JSON, UTF-8, whatever the header says;
/// 3. the header's `charset`;
/// 4. for playlists and stream manifests (HLS, DASH), UTF-8;
/// 5. for HTML and XML, the `<meta>` or `<?xml …?>` in the first 1024 bytes;
/// 6. UTF-8 if the bytes are that, and windows-1252 if not.
///
/// A name that stands for no encoding counts as none. Never fails: bytes that
/// mean nothing in the encoding become `U+FFFD`. The text takes at most three
/// bytes for each one of `body`, so a limit on the body limits the text too.
pub fn decode_text(mut body: Vec<u8>, content_type: Option<&HeaderValue>) -> String {
    let content_type = content_type.map_or(&b""[..], HeaderValue::as_bytes);
    let (encoding, mark) =
        Encoding::for_bom(&body).unwrap_or_else(|| (encoding_of(&body, content_type), 0));
    if encoding != UTF_8 {
        return decode(encoding, &body[mark..]);
    }
    body.drain(..mark);
    // Nearly every page: checked, not copied.
    String::from_utf8(body).unwrap_or_else(|error| decode(UTF_8, error.as_bytes()))
}

/// `body` as text, in as much memory as the text takes: how long it becomes is
/// found out first. The most it could become is three times the body, and for
/// a large one that is a lot to hold for nothing.
fn decode(encoding: &'static Encoding, body: &[u8]) -> String {
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut part = [0; 4096];
    let (mut rest, mut length) = (body, 0);
    loop {
        let (result, read, written, _) = decoder.decode_to_utf8(rest, &mut part, true);
        rest = &rest[read..];
        length += written;
        if result == CoderResult::InputEmpty {
            break;
        }
    }
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut text = String::with_capacity(length + SPARE);
    let mut rest = body;
    loop {
        let (result, read, _) = decoder.decode_to_string(rest, &mut text, true);
        rest = &rest[read..];
        if result == CoderResult::InputEmpty {
            return text;
        }
        text.reserve_exact(SPARE);
    }
}

/// Room for a few signs more: a decoder stops when the next one might not fit.
const SPARE: usize = 16;

/// Whether a `Content-Type` names an encoding that [`decode_text`] knows. If
/// not, a caller who knows better what the body is can look in it for one.
pub fn names_encoding(content_type: &HeaderValue) -> bool {
    charset_in(content_type.as_bytes()).is_some()
}

/// The encoding of a body without a byte order mark.
fn encoding_of(body: &[u8], content_type: &[u8]) -> &'static Encoding {
    let media_type = content_type.split(|b| *b == b';').next().unwrap_or(b"");
    let media_type = String::from_utf8_lossy(media_type.trim_ascii()).to_ascii_lowercase();
    if matches!(media_type.as_str(), "application/json" | "text/json")
        || media_type.ends_with("+json")
    {
        return UTF_8;
    }
    if let Some(named) = charset_in(content_type) {
        return named;
    }
    let head = &body[..body.len().min(DECLARED_WITHIN)];
    // A reply without a type is most likely a page.
    let html = media_type.is_empty() || media_type.contains("html");
    if is_manifest(&media_type, head, html) {
        return UTF_8;
    }
    let declared = if html {
        from_meta(head).or_else(|| from_xml(head))
    } else if media_type.ends_with("/xml") || media_type.ends_with("+xml") {
        from_xml(head)
    } else {
        None
    };
    declared.unwrap_or_else(|| guess(body))
}

/// Whether this is an HLS playlist or a DASH manifest. Servers often have no
/// type for them, so the first bytes count as well.
fn is_manifest(media_type: &str, head: &[u8], html: bool) -> bool {
    media_type.contains("mpegurl")
        || media_type.contains("dash+xml")
        || media_type.contains("mpeg.dash")
        || head.trim_ascii_start().starts_with(b"#EXTM3U")
        || (!html && after(head, b"<MPD").is_some())
}

/// For a body that nothing names an encoding for.
fn guess(body: &[u8]) -> &'static Encoding {
    match std::str::from_utf8(body) {
        Ok(_) => UTF_8,
        // Cut off within a character, by a limit or a lost connection. The
        // characters before it tell that it is one.
        Err(e) if e.error_len().is_none() && !body[..e.valid_up_to()].is_ascii() => UTF_8,
        Err(_) => WINDOWS_1252,
    }
}

/// The encoding with this name. Leaves out the ones the Encoding Standard
/// only knows by name (`iso-2022-kr`, `hz-gb-2312`): they would turn the page
/// into a single `U+FFFD`, links and all.
pub(crate) fn by_label(label: &[u8]) -> Option<&'static Encoding> {
    Encoding::for_label_no_replacement(label)
}

/// The encoding with this name, given by the page itself. It was read byte by
/// byte, so the page can't be in UTF-16 even if it says so.
fn by_own_label(label: &[u8]) -> Option<&'static Encoding> {
    let encoding = by_label(label)?;
    Some(if encoding == UTF_16LE || encoding == UTF_16BE {
        UTF_8
    } else if encoding == X_USER_DEFINED {
        WINDOWS_1252
    } else {
        encoding
    })
}

/// The encoding named by `text/html; charset=windows-1251`: a `Content-Type`,
/// or the `content` of a `<meta>` that stands in for one.
fn charset_in(content_type: &[u8]) -> Option<&'static Encoding> {
    by_label(charset_label(content_type)?)
}

fn charset_label(content_type: &[u8]) -> Option<&[u8]> {
    let mut rest = content_type;
    loop {
        rest = after(rest, b"charset")?.trim_ascii_start();
        let Some(value) = rest.strip_prefix(b"=") else {
            continue;
        };
        let value = value.trim_ascii_start();
        return match value.first()? {
            b'"' | b'\'' => quoted(value),
            _ => value
                .split(|b| b.is_ascii_whitespace() || *b == b';')
                .next(),
        };
    }
}

/// The encoding an XML declaration names: `<?xml version="1.0"
/// encoding="windows-1251"?>`.
fn from_xml(head: &[u8]) -> Option<&'static Encoding> {
    // UTF-16 without a mark, told by the shape of `<?x`.
    if head.starts_with(b"<\0?\0x\0") {
        return Some(UTF_16LE);
    }
    if head.starts_with(b"\0<\0?\0x") {
        return Some(UTF_16BE);
    }
    // Scripts leave blank lines before it.
    let rest = head.trim_ascii_start().strip_prefix(b"<?xml")?;
    let end = rest.iter().position(|b| *b == b'>')?;
    let value = after(&rest[..end], b"encoding")?
        .trim_ascii_start()
        .strip_prefix(b"=")?;
    by_own_label(quoted(value.trim_ascii_start())?)
}

/// The encoding the first `<meta>` to name a known one names. Tags cut off by
/// the end of `head` don't count, and neither do those in comments.
fn from_meta(head: &[u8]) -> Option<&'static Encoding> {
    let mut rest = head;
    loop {
        let open = rest.iter().position(|b| *b == b'<')?;
        rest = &rest[open + 1..];
        if rest.starts_with(b"!--") {
            // `<!-->` is a whole comment.
            rest = after(&rest[1..], b"-->")?;
            continue;
        }
        let first = *rest.strip_prefix(b"/").unwrap_or(rest).first()?;
        if !first.is_ascii_alphabetic() {
            // `<!doctype>` and `<?php ?>` have an end; a lone `<` is text.
            if matches!(rest[0], b'!' | b'?' | b'/') {
                rest = after(rest, b">")?;
            }
            continue;
        }
        let name = rest.iter().position(|b| ends_name(*b))?;
        let is_meta = rest[..name].eq_ignore_ascii_case(b"meta");
        rest = &rest[name..];

        // Read to the end for every tag: a `<meta>` in an attribute is none.
        let mut meta = Meta::default();
        while let Some((name, value)) = next_attribute(&mut rest)? {
            if is_meta {
                meta.add(name, value);
            }
        }
        if let Some(encoding) = meta.encoding() {
            return Some(encoding);
        }
    }
}

/// What the attributes of a `<meta>` say, the first of each name.
#[derive(Default)]
struct Meta<'a> {
    charset: Option<&'a [u8]>,
    http_equiv: Option<&'a [u8]>,
    content: Option<&'a [u8]>,
}

impl<'a> Meta<'a> {
    fn add(&mut self, name: &[u8], value: &'a [u8]) {
        let place = if name.eq_ignore_ascii_case(b"charset") {
            &mut self.charset
        } else if name.eq_ignore_ascii_case(b"http-equiv") {
            &mut self.http_equiv
        } else if name.eq_ignore_ascii_case(b"content") {
            &mut self.content
        } else {
            return;
        };
        place.get_or_insert(value);
    }

    fn encoding(&self) -> Option<&'static Encoding> {
        if let Some(label) = self.charset {
            return by_own_label(label);
        }
        // Only here is `content` a type, and not, say, a description.
        self.http_equiv
            .filter(|v| v.eq_ignore_ascii_case(b"content-type"))?;
        by_own_label(charset_label(self.content?)?)
    }
}

type Attribute<'a> = (&'a [u8], &'a [u8]);

/// Takes the next attribute of a tag off `rest`, or the `>` that ends the tag,
/// for which it is `Some(None)`. `None`: `rest` ended before the tag did.
fn next_attribute<'a>(rest: &mut &'a [u8]) -> Option<Option<Attribute<'a>>> {
    let start = rest
        .iter()
        .position(|b| !b.is_ascii_whitespace() && *b != b'/')?;
    let text = &rest[start..];
    if text[0] == b'>' {
        *rest = &text[1..];
        return Some(None);
    }
    // A `=` in front belongs to the name, so that each turn takes something.
    let end = 1 + text[1..].iter().position(|b| ends_name(*b) || *b == b'=')?;
    let name = &text[..end];
    let text = text[end..].trim_ascii_start();
    let Some(value) = text.strip_prefix(b"=") else {
        *rest = text;
        return Some(Some((name, b"")));
    };
    let value = value.trim_ascii_start();
    let (value, after) = match value.first()? {
        b'"' | b'\'' => {
            let inner = quoted(value)?;
            (inner, &value[inner.len() + 2..])
        }
        _ => {
            let end = value
                .iter()
                .position(|b| b.is_ascii_whitespace() || *b == b'>')?;
            value.split_at(end)
        }
    };
    *rest = after;
    Some(Some((name, value)))
}

/// Whether the name of a tag or an attribute is over at this byte.
fn ends_name(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>')
}

/// What stands between the quote `text` begins with and the next one like it.
fn quoted(text: &[u8]) -> Option<&[u8]> {
    let (quote, inner) = text.split_first()?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    inner.iter().position(|b| b == quote).map(|n| &inner[..n])
}

/// What follows the first `word` in `text`, whatever its case.
fn after<'a>(text: &'a [u8], word: &[u8]) -> Option<&'a [u8]> {
    let at = text
        .windows(word.len())
        .position(|w| w.eq_ignore_ascii_case(word))?;
    Some(&text[at + word.len()..])
}

#[cfg(test)]
mod tests {
    use encoding_rs::{
        BIG5, EUC_JP, EUC_KR, GB18030, GBK, ISO_2022_JP, KOI8_R, SHIFT_JIS, WINDOWS_1251,
    };

    use super::*;

    /// "Привет" in windows-1251.
    const HELLO_1251: &[u8] = b"\xcf\xf0\xe8\xe2\xe5\xf2";

    fn decode(content_type: &str, body: impl AsRef<[u8]>) -> String {
        let header = HeaderValue::from_str(content_type).expect("header");
        decode_text(body.as_ref().to_vec(), Some(&header))
    }

    fn name(encoding: Option<&'static Encoding>) -> &'static str {
        encoding.map_or("none", Encoding::name)
    }

    #[test]
    fn the_header_names_the_encoding() {
        for (header, want) in [
            ("text/html; charset=windows-1251", "windows-1251"),
            ("text/html;charset=cp1251", "windows-1251"),
            (
                "TEXT/HTML; Charset = \"Windows-1251\" ; x=y",
                "windows-1251",
            ),
            ("text/html; charset='windows-1251'", "windows-1251"),
            ("text/html; version=1; charset=koi8-r", "KOI8-R"),
            ("text/plain; charset=ISO-8859-1", "windows-1252"),
            ("text/html; charset=gb2312", "GBK"),
            ("text/html; charset-hint; charset=big5", "Big5"),
            ("text/html", "none"),
            ("text/html; charset", "none"),
            ("text/html; charset=", "none"),
            ("text/html; charset=\"windows-1251", "none"),
            ("text/html; charset=klingon", "none"),
            // The standard knows it by name only.
            ("text/html; charset=iso-2022-kr", "none"),
            ("", "none"),
        ] {
            assert_eq!(name(charset_in(header.as_bytes())), want, "{header}");
            let header = HeaderValue::from_str(header).expect("header");
            assert_eq!(names_encoding(&header), want != "none", "{header:?}");
        }
    }

    #[test]
    fn a_page_names_its_encoding() {
        for (page, want) in [
            ("<meta charset=windows-1251>", "windows-1251"),
            ("<META CHARSET='Windows-1251' />", "windows-1251"),
            ("<meta\n\tcharset = \"cp1251\"\n>", "windows-1251"),
            ("<meta/charset=\"cp1251\"/>", "windows-1251"),
            (
                r#"<meta http-equiv="Content-Type" content="text/html; charset=euc-kr">"#,
                "EUC-KR",
            ),
            (
                "<meta content='text/html;charset=Shift_JIS' http-equiv=content-type>",
                "Shift_JIS",
            ),
            (
                r#"<!DOCTYPE html><html lang="ru"><head><title>1 < 2</title><meta charset="koi8-r">"#,
                "KOI8-R",
            ),
            // The first one that names an encoding.
            ("<meta charset=klingon><meta charset=big5>", "Big5"),
            ("<meta charset=gbk><meta charset=big5>", "GBK"),
            ("<meta charset=gbk charset=big5>", "GBK"),
            // It would not have been readable.
            ("<meta charset=utf-16>", "UTF-8"),
            ("<meta charset=utf-16be>", "UTF-8"),
            ("<meta charset=x-user-defined>", "windows-1252"),
            // Not a word about the page's encoding.
            ("<!-- <meta charset=big5> --><meta charset=gbk>", "GBK"),
            ("<!--><meta charset=gbk>", "GBK"),
            ("<a title='<meta charset=big5>'><meta charset=gbk>", "GBK"),
            ("<?php '<meta charset=big5>' ?>", "none"),
            ("</meta charset=big5>", "none"),
            ("<metadata charset=big5>", "none"),
            ("<meta name=description content='charset=big5'>", "none"),
            ("<meta property=charset content=big5>", "none"),
            ("<p>charset=big5</p>", "none"),
            // Cut off: it may have gone on.
            ("<meta charset=iso-8859-1", "none"),
            ("<meta charset='big5'", "none"),
            ("<meta charset='big5", "none"),
            ("<meta charset=", "none"),
            ("<meta charset", "none"),
            ("<meta", "none"),
            ("<!-- <meta charset=big5>", "none"),
            ("<", "none"),
            ("", "none"),
        ] {
            assert_eq!(name(from_meta(page.as_bytes())), want, "{page}");
        }
    }

    #[test]
    fn an_xml_declaration_names_the_encoding() {
        for (xml, want) in [
            (
                r#"<?xml version="1.0" encoding="windows-1251"?>"#,
                "windows-1251",
            ),
            (
                "<?xml version='1.0' encoding = 'EUC-JP' standalone='no'?>",
                "EUC-JP",
            ),
            ("\r\n<?xml version='1.0' encoding='gbk'?>", "GBK"),
            ("<?xml version='1.0' encoding='utf-16'?>", "UTF-8"),
            ("<\0?\0x\0m\0l\0", "UTF-16LE"),
            ("\0<\0?\0x\0m\0l", "UTF-16BE"),
            ("<?xml version='1.0'?><a encoding='gbk'>", "none"),
            ("<?xml version='1.0' encoding=gbk?>", "none"),
            ("<?xml version='1.0' encoding='gbk?>", "none"),
            ("<?xml version='1.0' encoding='gbk'", "none"),
            ("<?xml", "none"),
        ] {
            assert_eq!(name(from_xml(xml.as_bytes())), want, "{xml}");
        }
    }

    #[test]
    fn the_first_word_on_the_encoding_counts() {
        let of = |content_type: &str, body: &str| {
            encoding_of(body.as_bytes(), content_type.as_bytes()).name()
        };
        let meta = "<meta charset=gbk>";
        let xml = "<?xml version='1.0' encoding='big5'?>";
        let both = format!("{xml}{meta}");

        assert_eq!(of("text/html; charset=koi8-r", meta), "KOI8-R");
        assert_eq!(of("text/html; charset=klingon", meta), "GBK");
        assert_eq!(of("text/html", &both), "GBK");
        assert_eq!(of("text/html", xml), "Big5");
        assert_eq!(of("application/xhtml+xml", xml), "Big5");
        assert_eq!(of("", meta), "GBK");
        // A `<meta>` in XML is data.
        assert_eq!(of("text/xml", &both), "Big5");
        assert_eq!(of("application/rss+xml", meta), "UTF-8");
        assert_eq!(of("text/plain", meta), "UTF-8");
        assert_eq!(of("text/plain; charset=gbk", "x"), "GBK");
    }

    #[test]
    fn a_page_is_searched_for_1024_bytes() {
        let page = |padding: usize| {
            let mut page = b"<title>".to_vec();
            page.resize(padding, b' ');
            page.extend_from_slice(b"<meta charset=windows-1251>");
            page.extend_from_slice(HELLO_1251);
            decode("text/html", page)
        };
        let meta = "<meta charset=windows-1251>".len();
        assert!(page(DECLARED_WITHIN - meta).ends_with("Привет"));
        assert!(page(DECLARED_WITHIN - meta + 1).ends_with("Ïðèâåò"));
    }

    #[test]
    fn a_byte_order_mark_comes_first() {
        let html = "text/html; charset=windows-1251";
        assert_eq!(decode(html, "\u{feff}Привет"), "Привет");
        assert_eq!(decode(html, b"\xff\xfe\x1f\x04@\x048\x04"), "При");
        assert_eq!(decode(html, b"\xfe\xff\x04\x1f\x04@\x048"), "При");
        assert_eq!(decode("application/json", "\u{feff}{}"), "{}");
        assert_eq!(decode("text/html", "\u{feff}"), "");
        // Bad bytes after a mark.
        assert_eq!(decode("text/html", b"\xef\xbb\xbfa\xff"), "a\u{fffd}");
    }

    #[test]
    fn json_is_utf_8() {
        let json = r#"{"title":"Привет"}"#;
        for header in [
            "application/json; charset=windows-1251",
            "Application/JSON ; charset=iso-8859-1",
            "text/json; charset=gbk",
            "application/ld+json; charset=utf-16",
        ] {
            assert_eq!(decode(header, json), json, "{header}");
        }
    }

    #[test]
    fn manifests_are_utf_8_unless_the_header_says_not() {
        let hls = b"#EXTM3U\n#EXTINF:4,\xcf \xd0\x9f\n";
        let read = "#EXTM3U\n#EXTINF:4,\u{fffd} П\n";
        for header in [
            "application/vnd.apple.mpegurl",
            "audio/x-mpegURL",
            "text/plain",
            "text/html",
            "application/octet-stream",
        ] {
            assert_eq!(decode(header, hls), read, "{header}");
        }
        assert_eq!(
            decode(
                "application/x-mpegurl; charset=windows-1251",
                b"#EXTM3U\n\xcf"
            ),
            "#EXTM3U\nП"
        );

        let dash = "<?xml version='1.0' encoding='gbk'?>\n<MPD><Label>Привет</Label></MPD>";
        for header in [
            "application/dash+xml",
            "video/vnd.mpeg.dash.mpd",
            "text/xml",
        ] {
            assert_eq!(decode(header, dash), dash, "{header}");
        }
    }

    #[test]
    fn without_a_name_it_is_utf_8_or_windows_1252() {
        assert_eq!(decode("text/html", "Привет, 世界"), "Привет, 世界");
        assert_eq!(decode("text/html", b"\xc9t\xe9 \x97 5 \x80"), "Été — 5 €");
        // Cut off within a character, as a limit does.
        let cut = &"Привет".as_bytes()[..11];
        assert_eq!(decode("text/html", cut), "Приве\u{fffd}");
        // Nothing before it tells what that byte is.
        assert_eq!(decode("text/html", b"caf\xe9"), "café");
        assert_eq!(decode_text(HELLO_1251.to_vec(), None), "Ïðèâåò");
        assert_eq!(decode_text(Vec::new(), None), "");
    }

    #[test]
    fn a_utf_8_page_with_bad_bytes_stays_utf_8() {
        let mut page = "<meta charset=utf-8>Привет ".as_bytes().to_vec();
        page.extend_from_slice(b"\xff\xfe \xe9!");
        assert_eq!(
            decode("text/html", &page),
            "<meta charset=utf-8>Привет \u{fffd}\u{fffd} \u{fffd}!"
        );
        assert_eq!(
            decode("text/html; charset=utf-8", b"caf\xe9!"),
            "caf\u{fffd}!"
        );
    }

    /// Neither panics nor makes much text out of few bytes, whatever comes.
    #[test]
    fn any_bytes_give_at_most_three_times_as_many() {
        const PIECES: &[&[u8]] = &[
            b"<meta ",
            b"<META/",
            b"charset",
            b"=",
            b"'",
            b"\"",
            b">",
            b"<",
            b"/",
            b"<!--",
            b"-->",
            b"<?xml ",
            b"encoding",
            b"?>",
            b"content",
            b"http-equiv",
            b"content-type",
            b";",
            b" ",
            b"gbk",
            b"utf-16",
            b"\xef\xbb\xbf",
            b"\xff\xfe",
            b"\xfe\xff",
            b"\x1b$B",
            b"\x1b(I",
            b"\x81",
            b"\x88\x62",
            b"\xf0\x9f",
            b"\x00",
            b"\xd8\x00",
            b"\x00\xdc",
            b"a",
            b"#EXTM3U",
        ];
        let encodings = [
            BIG5,
            EUC_JP,
            EUC_KR,
            GB18030,
            GBK,
            ISO_2022_JP,
            KOI8_R,
            SHIFT_JIS,
            UTF_8,
            UTF_16BE,
            UTF_16LE,
            WINDOWS_1251,
            WINDOWS_1252,
            X_USER_DEFINED,
        ];
        // A small generator (xorshift), so that every run is the same.
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        for round in 0..20_000 {
            let mut body = Vec::new();
            for _ in 0..random(24) {
                match random(4) {
                    0 => body.push(random(256) as u8),
                    _ => body.extend_from_slice(PIECES[random(PIECES.len())]),
                }
            }
            let encoding = encodings[random(encodings.len())].name();
            for header in [
                "text/html".to_owned(),
                "text/xml".to_owned(),
                format!("text/plain; charset={encoding}"),
            ] {
                let text = decode(&header, &body);
                assert!(
                    text.len() <= 3 * body.len(),
                    "round {round}, {header}: {} bytes of {body:x?}",
                    text.len()
                );
            }
        }
    }
}
