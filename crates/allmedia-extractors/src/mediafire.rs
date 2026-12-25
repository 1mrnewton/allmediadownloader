//! MediaFire file pages. See `docs/extractors/mediafire.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches, html,
    types::FileInfo, util::percent_decode,
};

use crate::github::url_with;

const ID: &str = "mediafire";

/// Defaults for values kept in the patch set.
const BASE: &str = "https://www.mediafire.com";
const BUTTON_ID: &str = "downloadButton";
const ENCODED_ATTR: &str = "data-scrambled-url";
const NAME_CLASS: &str = "dl-btn-label";
const PASSWORD_CLASS: &str = "passwordPrompt";
const ERROR_CLASS: &str = "error_msg_title";
const BLOCKED_CLASS: &str = "errorFileBlocked";

/// MediaFire file pages.
#[derive(Debug, Clone, Copy, Default)]
pub struct MediaFire;

/// What a MediaFire link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A file, by its key.
    File(String),
    Folder,
}

fn classify(url: &Url) -> Option<Link> {
    if !host_matches(url, "mediafire.com") {
        return None;
    }
    // `download1234.mediafire.com` serves the files themselves.
    let host = url.host_str()?.trim_end_matches('.');
    if !matches!(
        host,
        "mediafire.com" | "www.mediafire.com" | "m.mediafire.com"
    ) {
        return None;
    }
    let is_key = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["file" | "download" | "view" | "file_premium", key, ..] if is_key(key) => {
            Some(Link::File((*key).to_owned()))
        }
        ["folder", key, ..] if is_key(key) => Some(Link::Folder),
        [] | ["download.php"] => {
            // Old links are the bare key. Files have 11 or 15 characters,
            // folders 13.
            let key = url.query()?;
            match key.len() {
                _ if !is_key(key) => None,
                11 | 15 => Some(Link::File(key.to_owned())),
                13 => Some(Link::Folder),
                _ => None,
            }
        }
        _ => None,
    }
}

impl Extractor for MediaFire {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let key = match classify(url) {
                Some(Link::File(key)) => key,
                Some(Link::Folder) => return Err(ExtractError::NotSupported("MediaFire folders")),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let base = cx.patches().str(ID, "base", BASE);
            let page_url = url_with(ID, base, &["file", &key])?;
            let response = cx.get_any(&page_url, &[]).await?;
            if let Some(error) = response.status_error() {
                return Err(match refusal(error.into()) {
                    Refusal::Known(error) => error,
                    Refusal::OnThePage => {
                        let page = cx.read_refusal(response).await;
                        reason_on(&page, cx.patches()).unwrap_or(ExtractError::NotFound)
                    }
                });
            }
            let (final_url, page) = cx.read_text(response).await?;
            if classify(&final_url) == Some(Link::Folder) {
                return Err(ExtractError::NotSupported("MediaFire folders"));
            }
            let file = from_page(url, &page, cx.patches())?;
            Ok(Extraction::File(Box::new(file)))
        })
    }
}

/// What the status and the address of a refusal say.
#[derive(Debug)]
enum Refusal {
    Known(ExtractError),
    /// Not enough: the page has to tell.
    OnThePage,
}

/// A file that can't be had leads to `/error.php?errno=<n>`, which answers
/// 404 whatever the reason. The number tells the reasons apart; for one not
/// known here, the page says whether the file is gone or held back, and why.
fn refusal(error: ExtractError) -> Refusal {
    let refused = |why: &str| ExtractError::Refused(why.into());
    Refusal::Known(match error.http_status() {
        Some(404) => match error.http_url().and_then(error_number) {
            Some(320) => ExtractError::NotFound,
            Some(378) => refused("MediaFire removed this file for breaking its rules"),
            Some(380) => refused("MediaFire has blocked downloads of this file"),
            Some(382) => refused("the owner's MediaFire account is suspended"),
            _ => return Refusal::OnThePage,
        },
        Some(429) => ExtractError::RateLimited,
        _ => error,
    })
}

/// The `errno` in the address of an error page.
fn error_number(url: &Url) -> Option<u32> {
    let (_, number) = url.query_pairs().find(|(name, _)| name == "errno")?;
    number.parse().ok()
}

/// Why a file that exists is held back, from its error page. `None` if the
/// page is not about such a file.
fn reason_on(page: &str, patches: &PatchSet) -> Option<ExtractError> {
    let blocked = patches.str(ID, "blocked_class", BLOCKED_CLASS);
    if !html::tags(page, "body")
        .iter()
        .any(|t| has_class(t, blocked))
    {
        return None;
    }
    let heading = text_in(page, patches.str(ID, "error_class", ERROR_CLASS));
    Some(ExtractError::Refused(match heading {
        Some(heading) => format!("MediaFire says \"{heading}\""),
        None => "MediaFire is holding this file back".into(),
    }))
}

/// The text of the page's first element of this class, on one line and
/// without its full stop.
fn text_in(page: &str, class: &str) -> Option<String> {
    let mut rest = page;
    loop {
        rest = &rest[rest.find('<')? + 1..];
        let name = rest
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .filter(|name| !name.is_empty())
            .map(str::to_ascii_lowercase);
        // Also `</h2>`, `<!-- -->` and a bare "<".
        let Some(name) = name else { continue };
        let (tag, after) = rest.split_once('>')?;
        if html::tags(&format!("<{tag}>"), &name)
            .iter()
            .any(|t| has_class(t, class))
        {
            let end = after.to_ascii_lowercase().find(&format!("</{name}"))?;
            return plain_text(&after[..end]);
        }
        rest = after;
    }
}

/// What a piece of HTML shows, on one line. Control characters are dropped:
/// the text is printed in terminals, which obey them.
fn plain_text(html: &str) -> Option<String> {
    let mut parts = html.split('<');
    let mut text = parts.next()?.to_owned();
    for part in parts {
        // The rest of a tag, then text.
        text.push_str(part.split_once('>').map_or("", |(_, text)| text));
    }
    let text: String = html::unescape(&text)
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect();
    let words: Vec<&str> = text.split_whitespace().collect();
    let line = words.join(" ");
    let line = line.trim_end_matches('.');
    (!line.is_empty()).then(|| line.to_owned())
}

fn has_class(tag: &html::Tag, class: &str) -> bool {
    tag.attr("class")
        .is_some_and(|c| c.split_ascii_whitespace().any(|c| c == class))
}

/// Reads the file's name and link from its page. No I/O. The page also shows
/// a size, but a rounded one.
fn from_page(url: &Url, page: &str, patches: &PatchSet) -> Result<FileInfo, ExtractError> {
    let button_id = patches.str(ID, "button_id", BUTTON_ID);
    let button = html::tags(page, "a")
        .into_iter()
        .find(|t| t.attr("id") == Some(button_id));
    let divs = html::tags(page, "div");
    let by_class = |class: &str| divs.iter().find(|d| has_class(d, class));

    let link = button.as_ref().and_then(|b| {
        // Where the page hides the link, `href` is only a script stub.
        b.attr(patches.str(ID, "encoded_attr", ENCODED_ATTR))
            .and_then(decode_base64)
            .and_then(|link| web_link(&link))
            .or_else(|| web_link(b.attr("href")?))
    });
    let Some(link) = link else {
        if by_class(patches.str(ID, "password_class", PASSWORD_CLASS)).is_some() {
            return Err(ExtractError::Refused(
                "this MediaFire file is protected by a password".into(),
            ));
        }
        return Err(ExtractError::parse(ID, "no download link on the file page"));
    };

    let shown = by_class(patches.str(ID, "name_class", NAME_CLASS))
        .and_then(|d| d.attr("title"))
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned);
    let name = shown
        .or_else(|| {
            let last = link.path_segments()?.next_back()?;
            (!last.is_empty()).then(|| percent_decode(last))
        })
        .ok_or_else(|| ExtractError::parse(ID, "no file name on the file page"))?;
    Ok(FileInfo::new(ID, name, link, url.clone()))
}

fn web_link(link: &str) -> Option<Url> {
    let link = link.trim();
    let link = match link.strip_prefix("//") {
        Some(rest) => Url::parse(&format!("https://{rest}")),
        None => Url::parse(link),
    };
    link.ok().filter(|u| matches!(u.scheme(), "http" | "https"))
}

/// Standard base64, padding optional.
fn decode_base64(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut held) = (0u32, 0u32);
    for b in text.trim().trim_end_matches('=').bytes() {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = include_str!("../tests/fixtures/mediafire-file.html");
    const ENCODED: &str = include_str!("../tests/fixtures/mediafire-encoded.html");
    const PASSWORD: &str = include_str!("../tests/fixtures/mediafire-password.html");
    const BLOCKED: &str = include_str!("../tests/fixtures/mediafire-blocked.html");

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn read(page: &str) -> Result<FileInfo, ExtractError> {
        let link = url("https://www.mediafire.com/file/abcde12345fghij");
        from_page(&link, page, &PatchSet::new())
    }

    #[test]
    fn links() {
        let file = |key: &str| Some(Link::File(key.into()));
        for (link, expected) in [
            (
                "https://www.mediafire.com/file/abcde12345fghij",
                file("abcde12345fghij"),
            ),
            (
                "https://www.mediafire.com/file/abcde12345fghij/My+file.zip/file",
                file("abcde12345fghij"),
            ),
            (
                "http://mediafire.com/download/abcde12345fghij/a.zip",
                file("abcde12345fghij"),
            ),
            (
                "https://www.mediafire.com/view/abcde12345fghij/a.jpg/file",
                file("abcde12345fghij"),
            ),
            (
                "https://www.mediafire.com/?abcde12345fghij",
                file("abcde12345fghij"),
            ),
            (
                "https://www.mediafire.com/download.php?abcde12345f",
                file("abcde12345f"),
            ),
            (
                "https://www.mediafire.com/folder/abcde12345fgh/Stuff",
                Some(Link::Folder),
            ),
            (
                "https://www.mediafire.com/?abcde12345fgh",
                Some(Link::Folder),
            ),
            ("https://www.mediafire.com/", None),
            ("https://www.mediafire.com/?utm_source=x", None),
            ("https://www.mediafire.com/upgrade/", None),
            ("https://www.mediafire.com/file/", None),
            ("https://www.mediafire.com/error.php?errno=320", None),
            (
                "https://download1.mediafire.com/x/abcde12345fghij/a.zip",
                None,
            ),
            ("https://notmediafire.com/file/abcde12345fghij", None),
        ] {
            assert_eq!(classify(&url(link)), expected, "{link}");
        }
    }

    #[test]
    fn reads_the_button_and_the_name() {
        let file = read(PAGE).expect("file");
        assert_eq!(file.name, "Notes & drafts (final).tar.gz");
        assert_eq!(
            file.url.as_str(),
            "https://download1001.mediafire.com/t0k3n/abcde12345fghij/Notes+%26+drafts+%28final%29.tar.gz"
        );
        assert_eq!(file.size, None);
    }

    #[test]
    fn reads_an_encoded_link() {
        let file = read(ENCODED).expect("file");
        assert_eq!(
            file.url.as_str(),
            "https://download1001.mediafire.com/t0k3n/abcde12345fghij/notes.zip"
        );
        // No label on this page, so the link names the file.
        assert_eq!(file.name, "notes.zip");
    }

    #[test]
    fn pages_without_a_link() {
        let got = read(PASSWORD).map_err(|e| e.to_string());
        assert_eq!(
            got,
            Err("the site refused: this MediaFire file is protected by a password".into())
        );
        assert!(matches!(
            read("<html><body>Something new</body></html>"),
            Err(ExtractError::Parse { .. })
        ));
    }

    #[test]
    fn error_numbers() {
        for (link, expected) in [
            ("https://h/error.php?errno=378&origin=x", Some(378)),
            ("https://h/error.php?origin=x&errno=320", Some(320)),
            ("https://h/error.php?errno=", None),
            ("https://h/error.php?xerrno=378", None),
            ("https://h/errno=378", None),
        ] {
            assert_eq!(error_number(&url(link)), expected, "{link}");
        }
    }

    #[test]
    fn reasons_in_the_address() {
        use allmedia_net::StatusCode as S;
        let failed = |status, link: &str| {
            let error = allmedia_net::NetError::Status {
                status,
                url: url(link),
            };
            refusal(ExtractError::Net(error))
        };
        for number in [378, 380, 382] {
            let link = format!("https://www.mediafire.com/error.php?errno={number}&origin=x");
            let got = failed(S::NOT_FOUND, &link);
            assert!(
                matches!(got, Refusal::Known(ExtractError::Refused(_))),
                "{number}: {got:?}"
            );
        }
        let got = failed(
            S::NOT_FOUND,
            "https://www.mediafire.com/error.php?errno=320",
        );
        assert!(
            matches!(got, Refusal::Known(ExtractError::NotFound)),
            "{got:?}"
        );
        for link in [
            "https://www.mediafire.com/error.php?errno=399",
            "https://www.mediafire.com/file/abcde12345fghij",
        ] {
            let got = failed(S::NOT_FOUND, link);
            assert!(matches!(got, Refusal::OnThePage), "{link}: {got:?}");
        }
        let got = failed(S::TOO_MANY_REQUESTS, "https://www.mediafire.com/");
        assert!(
            matches!(got, Refusal::Known(ExtractError::RateLimited)),
            "{got:?}"
        );
        let got = failed(S::BAD_GATEWAY, "https://www.mediafire.com/");
        assert!(
            matches!(&got, Refusal::Known(e) if e.http_status() == Some(502)),
            "{got:?}"
        );
    }

    #[test]
    fn reasons_on_the_page() {
        let read = |page: &str| reason_on(page, &PatchSet::new()).map(|e| e.to_string());
        let says = |words: &str| Some(format!("the site refused: MediaFire says \"{words}\""));
        assert_eq!(read(BLOCKED), says("File Held & Reviewed"));
        assert_eq!(read(&BLOCKED.replace("errorFileBlocked", "x")), None);
        assert_eq!(read(""), None);

        let page = |inside: &str| format!("<body class='errorFileBlocked'>{inside}</body>");
        for heading in [
            "<h2 class=\"x error_msg_title\">Held</h2>",
            "<h2 class='error_msg_title'>Held</h2>",
            "<h2 id=a class=error_msg_title>Held.</h2>",
            "<H2 class=\"error_msg_title\"><b>Held</b></H2>",
            "<h2 class=\"error_msg_title\"><!-- why -->Held<br></h2>",
            "a < b <p>x</p><div class=\"error_msg_title\">Held</div>",
        ] {
            assert_eq!(read(&page(heading)), says("Held"), "{heading}");
        }
        assert_eq!(
            read(&page(
                "<h2 class=\"error_msg_title\">File\u{1b}]0;x\u{7}\r\n  <i>Held</i> &#27;back&#10;now </h2>"
            )),
            says("File]0;x Held back now")
        );
        // Held back, whether or not the page can be read further.
        for heading in [
            "",
            "<h2>Held</h2>",
            "<h2 class=\"error_msg_title\"> </h2>",
            "<h2 class=\"error_msg_title\">Hel",
            "<h2 class=\"error_msg",
        ] {
            assert_eq!(
                read(&page(heading)).as_deref(),
                Some("the site refused: MediaFire is holding this file back"),
                "{heading}"
            );
        }
    }

    #[test]
    fn base64() {
        for (text, expected) in [
            ("", Some("")),
            ("YQ==", Some("a")),
            ("YWI", Some("ab")),
            ("aHR0cDovL2EvPz8/fn5+", Some("http://a/???~~~")),
            ("a b", None),
        ] {
            assert_eq!(decode_base64(text).as_deref(), expected, "{text}");
        }
    }
}
