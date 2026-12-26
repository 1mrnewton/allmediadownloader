//! Just enough HTML reading for extractors: tags and their attributes,
//! `<meta>` values, `<title>`, `<script>` contents and entity decoding.
//!
//! Not a full HTML parser, on purpose. Extractors look for a few well-known
//! tags in pages that are mostly machine-generated, and a tolerant scanner
//! does that in a few hundred lines without a dependency.

use std::borrow::Cow;

/// One start tag: lowercase attribute names, decoded values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub attrs: Vec<(String, String)>,
}

impl Tag {
    /// The value of attribute `name` (lowercase), if present.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Every `<name ...>` start tag, in document order. `name` is lowercase.
pub fn tags(html: &str, name: &str) -> Vec<Tag> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{name}");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find(&open) {
        let start = from + i + open.len();
        from = start;
        // `<metadata>` is not `<meta>`.
        match lower.as_bytes().get(start) {
            Some(b) if b.is_ascii_whitespace() || *b == b'>' || *b == b'/' => {}
            _ => continue,
        }
        let (tag, end) = start_tag(html, start);
        out.push(tag);
        from = end;
    }
    out
}

/// The start tag whose name ends at `after_name`, and the offset just past
/// it. For a caller that finds the tags itself.
pub(crate) fn start_tag(html: &str, after_name: usize) -> (Tag, usize) {
    let (attrs, end) = attributes(html, after_name);
    (Tag { attrs }, end)
}

/// Parses attributes from `start` up to the closing `>`. Returns them and
/// the offset just past the tag.
fn attributes(html: &str, start: usize) -> (Vec<(String, String)>, usize) {
    let bytes = html.as_bytes();
    let mut attrs = Vec::new();
    let mut i = start;
    loop {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= bytes.len() {
            return (attrs, i);
        }
        if bytes[i] == b'>' {
            return (attrs, i + 1);
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let name = html[name_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                let value_start = i + 1;
                let value_end = html[value_start..]
                    .bytes()
                    .position(|b| b == quote)
                    .map_or(bytes.len(), |p| value_start + p);
                value = unescape(&html[value_start..value_end]).into_owned();
                i = (value_end + 1).min(bytes.len());
            } else {
                let value_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                value = unescape(&html[value_start..i]).into_owned();
            }
        }
        if !name.is_empty() {
            attrs.push((name, value));
        }
    }
}

/// `<meta>` values as `(key, content)`, where the key is the tag's
/// `property`, `name` or `itemprop`, lowercased (`og:video`, `twitter:title`).
pub fn meta(html: &str) -> Vec<(String, String)> {
    tags(html, "meta")
        .into_iter()
        .filter_map(|tag| {
            let key = tag
                .attr("property")
                .or_else(|| tag.attr("name"))
                .or_else(|| tag.attr("itemprop"))?
                .to_ascii_lowercase();
            let content = tag.attr("content")?.trim().to_owned();
            Some((key, content))
        })
        .collect()
}

/// The first non-empty value for `key` in [`meta`] output.
pub fn meta_value<'a>(meta: &'a [(String, String)], key: &str) -> Option<&'a str> {
    meta.iter()
        .find(|(k, v)| k == key && !v.is_empty())
        .map(|(_, v)| v.as_str())
}

/// The page's `<title>`, decoded and trimmed.
pub fn title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let open = lower.find("<title")?;
    let start = open + lower[open..].find('>')? + 1;
    let end = start + lower[start..].find("</title")?;
    let text = unescape(html[start..end].trim()).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Elements with nothing but text in them for a browser, whatever it looks
/// like. What is in a `<template>` are elements, but not those of the page.
const NO_ELEMENTS_IN: &[&str] = &[
    "title", "textarea", "script", "style", "template", "iframe", "noembed", "noframes", "xmp",
];

/// What the relative links of a page start from: the `href` of its first
/// `<base>` that has one, itself perhaps relative to the page. One in a
/// comment or in an element of [`NO_ELEMENTS_IN`] is not on the page, nor is
/// one in an attribute, such as the `srcdoc` of a frame.
pub(crate) fn base(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut at = 0;
    loop {
        at += lower[at..].find('<')? + 1;
        let rest = &lower[at..];
        if rest.starts_with("!--") {
            // Looked for from the opening dashes on: `<!-->` is a comment.
            at += 1 + rest[1..].find("-->")? + "-->".len();
        } else if rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
            let name = rest
                .find(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/'))
                .map_or(rest, |end| &rest[..end]);
            let (tag, end) = start_tag(html, at + name.len());
            at = end;
            if name == "base" {
                if let Some(href) = tag.attr("href") {
                    return Some(href.trim().to_owned());
                }
            } else if NO_ELEMENTS_IN.contains(&name) {
                at += lower[at..].find(&format!("</{name}"))?;
            }
        }
    }
}

/// Whether the lowercase text after a `<` is a tag of this name:
/// `<videos>` is no `<video>`.
pub(crate) fn is_named(rest: &str, name: &str) -> bool {
    rest.strip_prefix(name)
        .and_then(|after| after.bytes().next())
        .is_some_and(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
}

/// Contents of every `<script>` whose `type` is `script_type` (for example
/// `application/ld+json`).
pub fn scripts(html: &str, script_type: &str) -> Vec<String> {
    scripts_where(html, |tag| {
        tag.attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case(script_type))
    })
}

/// Contents of the `<script>` with this `id`, where many sites keep their
/// page state as JSON.
pub fn script_by_id(html: &str, id: &str) -> Option<String> {
    scripts_where(html, |tag| tag.attr("id") == Some(id))
        .into_iter()
        .next()
}

fn scripts_where(html: &str, wanted: impl Fn(&Tag) -> bool) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find("<script") {
        let start = from + i + "<script".len();
        let (attrs, body_start) = attributes(html, start);
        let Some(len) = lower[body_start..].find("</script") else {
            break;
        };
        if wanted(&Tag { attrs }) {
            out.push(html[body_start..body_start + len].to_owned());
        }
        from = body_start + len;
    }
    out
}

/// Longest character reference looked at, from `&` to `;`, in bytes.
const MAX_REFERENCE: usize = 12;

/// Decodes HTML character references (`&amp;`, `&#39;`, `&#x2F;`, ...).
/// Unknown named references are left as they are.
pub fn unescape(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        // Search bytes, not text: the window may end inside a character.
        let window = &rest.as_bytes()[..rest.len().min(MAX_REFERENCE)];
        let Some(semi) = window.iter().position(|b| *b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html><html><head>
        <TITLE> Cats &amp; dogs </TITLE>
        <meta property="og:title" content="A &quot;great&quot; video">
        <meta name=twitter:card content=player>
        <META PROPERTY='og:video' CONTENT='https://cdn.example/v.mp4?a=1&amp;b=2' />
        <metadata property="og:video" content="nope">
        <script type="application/ld+json">{"@type":"VideoObject","name":"x"}</script>
        <script>var a = "<meta property='og:video' content='inline'>";</script>
        </head><body><video src="/clip.webm" controls></video></body></html>"#;

    #[test]
    fn reads_meta() {
        let m = meta(PAGE);
        assert_eq!(meta_value(&m, "og:title"), Some(r#"A "great" video"#));
        assert_eq!(meta_value(&m, "twitter:card"), Some("player"));
        assert_eq!(
            meta_value(&m, "og:video"),
            Some("https://cdn.example/v.mp4?a=1&b=2")
        );
        assert!(!m.iter().any(|(_, v)| v == "nope"));
    }

    #[test]
    fn reads_title_scripts_and_tags() {
        assert_eq!(title(PAGE).as_deref(), Some("Cats & dogs"));
        let ld = scripts(PAGE, "application/ld+json");
        assert_eq!(ld, [r#"{"@type":"VideoObject","name":"x"}"#]);
        let video = tags(PAGE, "video");
        assert_eq!(video.len(), 1);
        assert_eq!(video[0].attr("src"), Some("/clip.webm"));
        assert_eq!(video[0].attr("controls"), Some(""));
    }

    #[test]
    fn the_base_of_relative_links() {
        for (page, want) in [
            (r#"<base href="/f/"><base href="/g/">"#, Some("/f/")),
            (
                r#"<BASE target=_blank /><Base HREF=" https://x.test/?a&amp;b ">"#,
                Some("https://x.test/?a&b"),
            ),
            (r#"<basefont href="/f/"><p base href="/f/">"#, None),
            (
                r#"<!-- <base href="/a/"> --><script>x = '<base href="/b/">'</script>
                   <template><base href="/c/"></template><base href="/d/">"#,
                Some("/d/"),
            ),
            (r#"<!-- <base href="/a/">"#, None),
            // In an attribute it is text.
            (
                r#"<iframe srcdoc="<base href='https://ads.example/'><p>x"></iframe>"#,
                None,
            ),
            (
                r#"<div data-html='<base href="https://ads.example/">'><base href="/d/">"#,
                Some("/d/"),
            ),
            (
                r#"<script data-x="</script><base href='/a/'>">"<base href='/b/'>"</script><base href=/d/>"#,
                Some("/d/"),
            ),
            ("a < b <br/><base href=/d/>", Some("/d/")),
            // Where a page has only text.
            (
                r#"<title>The <base href="https://ads.example/"> tag</title>"#,
                None,
            ),
            (
                r#"<TITLE lang=en>The <base href="/a/"> tag</TITLE ><base href="/d/">"#,
                Some("/d/"),
            ),
            (
                r#"<textarea rows=2><base href="https://ads.example/"></textarea>"#,
                None,
            ),
            (
                r#"<iframe src="/x"><base href="/a/"></iframe><xmp><base href="/b/"></xmp>
                   <noframes><base href="/c/"></noframes><base href="/d/">"#,
                Some("/d/"),
            ),
            (r#"<title>Never closed <base href="/a/">"#, None),
            (r#"<titles><base href="/d/">"#, Some("/d/")),
            ("<base", None),
            ("<base href", Some("")),
            ("<", None),
            ("", None),
        ] {
            assert_eq!(base(page).as_deref(), want, "{page}");
        }
        // Openings that never close.
        for open in [
            "<", "<!--", "<script>", "<title>", "<base>", "<style ", "<p", "<p a=\"", "<p>",
        ] {
            let _ = base(&open.repeat(1024 * 1024));
        }
    }

    #[test]
    fn one_start_tag() {
        let html = r#"<video src="/a>b.mp4" loop><source>"#;
        let (tag, end) = start_tag(html, "<video".len());
        assert_eq!(tag.attr("src"), Some("/a>b.mp4"));
        assert_eq!(tag.attr("loop"), Some(""));
        assert_eq!(&html[end..], "<source>");
        assert_eq!(start_tag("<video", 6), (Tag { attrs: vec![] }, 6));
    }

    #[test]
    fn entities() {
        assert_eq!(unescape("a &lt;b&gt; &#39;c&#x27; &#47;"), "a <b> 'c' /");
        assert_eq!(unescape("AT&T &unknown; & ;"), "AT&T &unknown; & ;");
        assert!(matches!(unescape("plain"), Cow::Borrowed(_)));
    }

    #[test]
    fn ampersand_near_multibyte_text() {
        assert_eq!(unescape("Rock & roll 🌅"), "Rock & roll 🌅");
        // The character starts at every distance from the '&', so it also
        // straddles the end of the search window.
        for offset in 1..=14 {
            for c in ["é", "€", "🌅"] {
                let s = format!("&{}{c}; tail", "x".repeat(offset - 1));
                assert_eq!(unescape(&s), s, "offset {offset}");
            }
        }
        assert_eq!(unescape("é&amp;🌅&#x1F305;"), "é&🌅🌅");
    }

    #[test]
    fn unescape_never_panics() {
        const PARTS: [&str; 14] = [
            "&",
            ";",
            "#",
            "x",
            "amp",
            "&#",
            "&lt;",
            "9999999999",
            "D800",
            " ",
            "é",
            "€",
            "🌅",
            "\u{301}",
        ];
        // A fixed xorshift sequence: the same strings on every run.
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..5_000 {
            let mut s = String::new();
            for _ in 0..12 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                s.push_str(PARTS[(state >> 32) as usize % PARTS.len()]);
            }
            let _ = unescape(&s);
        }
    }

    #[test]
    fn tolerates_broken_markup() {
        assert!(tags("<meta content=\"unterminated", "meta").len() == 1);
        assert!(title("<title>no end").is_none());
        assert!(scripts("<script type=x>no end", "x").is_empty());
    }
}
