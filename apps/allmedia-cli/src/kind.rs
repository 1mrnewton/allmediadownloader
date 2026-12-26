//! What a saved file is, told from its first bytes, where its name says
//! something else: a page that asks for a login under `album.zip`, or a WebM
//! under the `clip.mp4` of an `--output`.
//!
//! The bytes and not the server's `Content-Type`: there are servers that call
//! every file a web page, and the core doesn't tell what this one said. A page
//! need not begin with a tag, so under the name of a kind that is never text,
//! all text is told.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

/// How much of the file is read. A web page can begin with a long comment.
const HEAD: u64 = 4096;

/// Extensions of web pages, and of text that can hold the code of one.
const PAGES: [&str; 28] = [
    "html", "htm", "xhtml", "xht", "shtml", "phtml", "php", "php3", "php5", "asp", "aspx", "ashx",
    "jsp", "jspx", "jsf", "do", "cgi", "cfm", "hta", "txt", "text", "md", "xml", "svg", "vue",
    "eml", "mht", "mhtml",
];

/// What a page can begin with: the tags of the "MIME Sniffing" standard of the
/// WHATWG (7.1), and behind them others that the messages of servers begin
/// with. After the tag comes a space or its end.
const TAGS: [&str; 21] = [
    "<!doctype html",
    "<html",
    "<head",
    "<script",
    "<iframe",
    "<h1",
    "<div",
    "<font",
    "<table",
    "<a",
    "<style",
    "<title",
    "<b",
    "<body",
    "<br",
    "<p",
    "<meta",
    "<center",
    "<h2",
    "<h3",
    "<form",
];

/// Extensions of files that are never text, beside those of video and sound.
/// Not `doc` and `xls`, which sites give to tables of text too, and not `bin`,
/// which can be a script with a program behind it.
const NEVER_TEXT: [&str; 43] = [
    "zip", "7z", "rar", "gz", "tgz", "bz2", "xz", "zst", "tar", "cab", "jar", "apk", "ipa", "exe",
    "msi", "dll", "dmg", "deb", "rpm", "iso", "img", "jpg", "jpeg", "png", "gif", "webp", "avif",
    "heic", "bmp", "tif", "tiff", "ico", "psd", "pdf", "docx", "xlsx", "pptx", "odt", "ods",
    "epub", "mobi", "ttf", "otf",
];

/// Containers of video and sound: what a file of the kind is called, and the
/// extensions it can have, the usual one first.
const MP4: Kind = (
    "an MP4 file",
    &["mp4", "m4v", "m4a", "m4b", "mov", "3gp", "3g2", "f4v"],
);
const WEBM: Kind = ("a WebM file", &["webm", "weba", "mkv", "mka"]);
const MATROSKA: Kind = ("a Matroska (MKV) file", &["mkv", "mka", "mk3d", "mks"]);
const OGG: Kind = ("an Ogg file", &["ogg", "oga", "ogv", "opus", "ogx"]);

type Kind = (&'static str, &'static [&'static str]);

/// The other common extensions of video and sound.
const OTHER_MEDIA: [&str; 17] = [
    "mp3", "mp2", "aac", "ac3", "flac", "wav", "aif", "aiff", "wma", "wmv", "avi", "flv", "mpg",
    "mpeg", "vob", "ts", "m2ts",
];

/// What a file is whose name promises something else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disguise {
    Page,
    /// Text of any kind, where there is never any.
    Text,
}

/// Whether the file is what a site sent in place of the one it is named after.
pub(crate) fn disguise(file: &Path) -> Option<Disguise> {
    if !promises_no_page(file) {
        return None;
    }
    let (ext, head) = (extension(file), from_utf16(head(file).ok()?));
    // Of the media, `ts` is code as well.
    let is_never_text = NEVER_TEXT.contains(&&*ext) || (is_media(&ext) && ext != "ts");
    if is_page(&head) {
        Some(Disguise::Page)
    } else {
        (is_never_text && is_text(&head)).then_some(Disguise::Text)
    }
}

/// The name is one of a file that can't be a web page: `album.zip`.
pub(crate) fn promises_no_page(name: &Path) -> bool {
    let ext = extension(name);
    // Digits alone are the end of a version, and no extension.
    ext.contains(|c: char| c.is_ascii_alphabetic()) && !PAGES.contains(&&*ext)
}

/// What `file` is, in words, and the usual extension of that, if it is another
/// kind of video or sound than its name says.
pub(crate) fn misnamed_media(file: &Path) -> Option<(&'static str, &'static str)> {
    let ext = extension(file);
    let (name, exts) = is_media(&ext).then(|| container(&head(file).ok()?))??;
    (!exts.contains(&&*ext)).then_some((name, exts[0]))
}

fn is_media(ext: &str) -> bool {
    [MP4.1, WEBM.1, MATROSKA.1, OGG.1, &OTHER_MEDIA]
        .iter()
        .any(|exts| exts.contains(&ext))
}

fn extension(file: &Path) -> String {
    let ext = file.extension().unwrap_or_default();
    ext.to_string_lossy().to_ascii_lowercase()
}

fn head(file: &Path) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    File::open(file)?.take(HEAD).read_to_end(&mut head)?;
    Ok(head)
}

/// A text in UTF-16 that says so in its first two bytes, as UTF-8. The same
/// bytes, if they are anything else.
fn from_utf16(head: Vec<u8>) -> Vec<u8> {
    let unit = match head[..] {
        [0xff, 0xfe, ..] => u16::from_le_bytes,
        [0xfe, 0xff, ..] => u16::from_be_bytes,
        _ => return head,
    };
    let (units, _) = head[2..].as_chunks();
    let mut units: Vec<u16> = units.iter().map(|bytes| unit(*bytes)).collect();
    // The last letter can be cut off after its first half.
    units.pop_if(|unit| (0xd800..0xdc00).contains(unit));
    String::from_utf16(&units).map_or(head, String::into_bytes)
}

fn is_page(head: &[u8]) -> bool {
    let mut rest = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    loop {
        rest = rest.trim_ascii_start();
        // A page can have comments and `<?xml ... ?>` before its first tag.
        let end: &[u8] = if rest.starts_with(b"<!--") {
            b"-->"
        } else if rest.starts_with(b"<?xml") {
            b"?>"
        } else {
            break;
        };
        let Some(at) = rest.windows(end.len()).position(|w| w == end) else {
            return false;
        };
        rest = &rest[at + end.len()..];
    }
    TAGS.iter().any(|tag| {
        let (start, behind) = rest.split_at(tag.len().min(rest.len()));
        start.eq_ignore_ascii_case(tag.as_bytes())
            && matches!(behind.first(), Some(b'>' | b' ' | b'\t' | b'\r' | b'\n'))
    })
}

/// Whether the file begins with text and nothing else, in whatever encoding:
/// many servers have one of their own for French, Russian or Chinese. Those
/// don't use the bytes that the standard above calls binary, and every other
/// file has one of them, most of them soon.
fn is_text(head: &[u8]) -> bool {
    let is_binary = |b: &u8| matches!(b, 0..=8 | 0x0b | 0x0e..=0x1a | 0x1c..=0x1f);
    // A PDF can be written in letters alone.
    !head.is_empty() && !head.iter().any(is_binary) && !has(head, b"%PDF-")
}

fn has(head: &[u8], text: &[u8]) -> bool {
    head.windows(text.len()).any(|w| w == text)
}

fn container(head: &[u8]) -> Option<Kind> {
    match head {
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some(MP4),
        // An EBML header, which names what it is the header of.
        [0x1a, 0x45, 0xdf, 0xa3, ..] if has(head, b"webm") => Some(WEBM),
        [0x1a, 0x45, 0xdf, 0xa3, ..] if has(head, b"matroska") => Some(MATROSKA),
        [b'O', b'g', b'g', b'S', ..] => Some(OGG),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// A folder of the test's own inside the build's output.
    fn with_folder(name: &str, test: impl FnOnce(&Path)) {
        let exe = std::env::current_exe().unwrap();
        let folder = exe.with_file_name(format!("amd-kind-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        test(&folder);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// As a file in UTF-16 begins, in the usual order of the bytes.
    fn utf16le(text: &str) -> Vec<u8> {
        let units = "\u{feff}".encode_utf16().chain(text.encode_utf16());
        units.flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn a_page_is_known_by_its_first_tag() {
        for (page, text) in [
            (true, "<!DOCTYPE html><title>Log in</title>"),
            (true, "\u{feff}\r\n <html lang=\"en\">"),
            (true, "<!-- (c) --> <!-- x -->\n<Html>"),
            (true, "<?xml version=\"1.0\"?>\n<!DOCTYPE html PUBLIC"),
            (true, "<p>Not found"),
            (true, "<meta http-equiv=\"refresh\" content=\"0\">"),
            (true, "<center><h1>403 Forbidden</h1></center>"),
            (true, "<h2>Your link has expired</h2>"),
            (true, "<form action=/login method=post>"),
            (false, ""),
            (false, "<"),
            (false, "<htm"),
            (false, "<html"),
            (false, "<!-- never closed <html>"),
            (false, "<pre>x</pre>"),
            (false, "<?xml version=\"1.0\"?><rss>"),
            (false, "PK\u{3}\u{4} <html>"),
            (false, "a text about <html> and <body>"),
        ] {
            assert_eq!(is_page(text.as_bytes()), page, "{text:?}");
        }
    }

    #[test]
    fn text_is_told_where_there_is_never_any() {
        let (page, text) = (Some(Disguise::Page), Some(Disguise::Text));
        let long = [b"Not here. ".repeat(500), b"\0".into()].concat();
        // The last letter that is read is cut in half.
        let cut = [vec![b'x'; HEAD as usize - 1], "é".into()].concat();
        // An answer in German, a page, and a text of which only half of the
        // last letter is read.
        let utf16 = utf16le("Größe unbekannt.\r\n");
        let utf16_be: Vec<_> = utf16.chunks(2).flat_map(|u| [u[1], u[0]]).collect();
        let utf16_page = utf16le("<html lang=\"de\">");
        let utf16_cut = utf16le(&("xx".to_owned() + &"\u{1f512}".repeat(2000)));
        let utf16_binary = [&utf16[..], b"\x01\x00"].concat();
        with_folder("text", |folder| {
            for (name, body, want) in [
                ("a.zip", b"File not found.".as_slice(), text),
                ("a.ZIP", b"\xef\xbb\xbfNicht gefunden: \xc3\xbc\r\n", text),
                ("a.zip", b"<?xml version=\"1.0\"?><Error>", text),
                ("a.zip", b"{\"error\":\"expired\"}", text),
                ("a.mp4", b"File not found.", text),
                ("a.mp3", b"File not found.", text),
                ("a.pdf", b"File not found.", text),
                ("a.jpg", &long, text),
                ("a.jpg", &cut, text),
                // French, Russian and Chinese in encodings of their own, the
                // last without one letter of ASCII.
                ("a.zip", b"Fichier non trouv\xe9.", text),
                ("a.zip", b"<pre>Fichier non trouv\xe9</pre>", text),
                (
                    "a.mp4",
                    b"\xd4\xe0\xe9\xeb \xed\xe5 \xed\xe0\xe9\xe4\xe5\xed",
                    text,
                ),
                ("a.rar", b"\xce\xc4\xbc\xfe\xb2\xbb\xb4\xe6\xd4\xda", text),
                ("a.zip", &utf16, text),
                ("a.zip", &utf16_be, text),
                ("a.zip", &utf16_cut, text),
                ("a.zip", &utf16_page, page),
                ("a.csv", &utf16_page, page),
                ("a.zip", b"<h2>Your link has expired</h2>", page),
                ("a.csv", b"<h2>Your link has expired</h2>", page),
                ("a.html", b"<h2>Your link has expired</h2>", None),
                // Text can be right here.
                ("a.csv", b"a,b", None),
                ("a.bin", b"#!/bin/sh", None),
                ("a.ts", b"export {}", None),
                ("a.srt", b"1", None),
                ("a", b"File not found.", None),
                ("v1.2", b"File not found.", None),
                // These are what they say.
                ("a.zip", b"", None),
                ("a.zip", b"PK\x03\x04", None),
                ("a.bz2", b"BZh91AY&SY\x19\x93\x9bk\0\0\0\x01", None),
                ("a.mp3", b"\xff\xfb\x90d\0\x0f\xf0", None),
                ("a.aac", b"\xff\xf1P@!?\xfc\xde\x02\0Lavc", None),
                ("a.gz", b"\x1f\x8b\x08\x08\xb0O", None),
                ("a.jpg", b"\xff\xd8\xff\xe0\0\x10JFIF", None),
                ("a.mp3", b"\xff\xfe", None),
                ("a.mp3", &utf16_binary, None),
                ("a.pdf", b"%PDF-1.4\n1 0 obj", None),
                ("a.mp4", b"\0\0\0\x20ftypisom", None),
            ] {
                let file = folder.join(name);
                std::fs::write(&file, body).unwrap();
                assert_eq!(disguise(&file), want, "{name} {body:?}");
            }
            assert_eq!(disguise(&folder.join("none.zip")), None, "no such file");
        });
    }

    #[test]
    fn a_container_is_known_by_its_header() {
        let mp4 = b"\0\0\0\x20ftypisom".as_slice();
        let webm = b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm".as_slice();
        let mkv = b"\x1a\x45\xdf\xa3\xa3\x42\x86\x81\x01\x42\x82\x88matroska".as_slice();
        for (head, kind) in [
            (mp4, Some(MP4)),
            (webm, Some(WEBM)),
            (mkv, Some(MATROSKA)),
            (b"OggS\0", Some(OGG)),
            (b"\x1a\x45\xdf\xa3", None),
            (b"ftypisom", None),
            (b"", None),
        ] {
            assert_eq!(container(head), kind, "{head:?}");
        }
        // Only the names of video and sound say what to compare that with.
        with_folder("media", |folder| {
            for (name, head, want) in [
                ("a.mp4", webm, Some(("a WebM file", "webm"))),
                ("a.MP4", mkv, Some(("a Matroska (MKV) file", "mkv"))),
                ("a.webm", mp4, Some(("an MP4 file", "mp4"))),
                ("a.webm", mkv, Some(("a Matroska (MKV) file", "mkv"))),
                ("a.mp4", b"OggS\0", Some(("an Ogg file", "ogg"))),
                // The kind of the name is one that isn't looked for.
                ("a.mp3", mp4, Some(("an MP4 file", "mp4"))),
                ("a.flac", webm, Some(("a WebM file", "webm"))),
                ("a.ts", mp4, Some(("an MP4 file", "mp4"))),
                ("a.mp3", b"ID3\x03\0", None),
                // A WebM is a Matroska file too.
                ("a.mkv", webm, None),
                ("a.m4a", mp4, None),
                ("a.mp4", mp4, None),
                ("a.mp4", b"?", None),
                ("a.bin", webm, None),
                ("a", webm, None),
            ] {
                let file = folder.join(name);
                std::fs::write(&file, head).unwrap();
                assert_eq!(misnamed_media(&file), want, "{name}");
            }
            assert_eq!(
                misnamed_media(&folder.join("none.mp4")),
                None,
                "no such file"
            );
        });
    }
}
