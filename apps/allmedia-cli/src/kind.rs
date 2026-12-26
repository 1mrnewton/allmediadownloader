//! What a saved file is, told from its first bytes, where its name says
//! something else: a page that asks for a login under `album.zip`, or a WebM
//! under the `clip.mp4` of an `--output`.
//!
//! The bytes and not the server's `Content-Type`: there are servers that call
//! every file a web page.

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

/// What a page can begin with, by the "MIME Sniffing" standard of the WHATWG
/// (7.1). Behind it comes a space or the end of the tag.
const TAGS: [&str; 16] = [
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

/// The file is a web page, and its name promises something else.
pub(crate) fn is_page_in_disguise(file: &Path) -> bool {
    promises_no_page(file) && head(file).is_ok_and(|head| is_page(&head))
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
    let is_media = [MP4.1, WEBM.1, MATROSKA.1, OGG.1, &OTHER_MEDIA]
        .iter()
        .any(|exts| exts.contains(&&*ext));
    let (name, exts) = is_media.then(|| container(&head(file).ok()?))??;
    (!exts.contains(&&*ext)).then_some((name, exts[0]))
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

fn container(head: &[u8]) -> Option<Kind> {
    let has = |text: &[u8]| head.windows(text.len()).any(|w| w == text);
    match head {
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some(MP4),
        // An EBML header, which names what it is the header of.
        [0x1a, 0x45, 0xdf, 0xa3, ..] if has(b"webm") => Some(WEBM),
        [0x1a, 0x45, 0xdf, 0xa3, ..] if has(b"matroska") => Some(MATROSKA),
        [b'O', b'g', b'g', b'S', ..] => Some(OGG),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_page_is_known_by_its_first_tag() {
        for (page, text) in [
            (true, "<!DOCTYPE html><title>Log in</title>"),
            (true, "\u{feff}\r\n <html lang=\"en\">"),
            (true, "<!-- (c) --> <!-- x -->\n<Html>"),
            (true, "<?xml version=\"1.0\"?>\n<!DOCTYPE html PUBLIC"),
            (true, "<p>Not found"),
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
        let exe = std::env::current_exe().unwrap();
        let folder = exe.with_file_name(format!("amd-kind-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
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
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(misnamed_media(&folder.join("a.mp4")), None, "no such file");
    }
}
