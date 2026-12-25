//! Shared Dropbox links. See `docs/extractors/dropbox.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, html,
    types::FileInfo, util::percent_decode,
};

use crate::gdrive::name_from_disposition;

const ID: &str = "dropbox";

/// Defaults for values kept in the [`PatchSet`].
const BASE_URL: &str = "https://www.dropbox.com";
const PASSWORD_PATH: &str = "/sm/password";
const TRAFFIC_TEXT: &str = "generating too much traffic";
const SIGN_IN_TITLE: &str = "Log in";

/// Titles of the pages for a link that is deleted, wrong or no longer shared.
const GONE_TITLES: [&str; 4] = ["Invalid Link", "No Access", "Error", "404"];

/// Shared Dropbox files, and folders as one zip.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dropbox;

/// A shared link, reduced to what a download needs.
#[derive(Debug, PartialEq, Eq)]
struct Link {
    /// The link's path, percent-encoded as it came.
    path: String,
    /// The name to use if Dropbox doesn't send one.
    name: String,
}

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https")
        || !matches!(url.host_str()?, "dropbox.com" | "www.dropbox.com")
    {
        return None;
    }
    let mut parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        // The embedded viewer's form of a link; it can't download.
        ["e", "scl", ..] => drop(parts.remove(0)),
        // What Dropbox itself redirects `/s/` links to.
        ["s", "dl" | "raw", _id, ..] => drop(parts.remove(1)),
        _ => {}
    }
    let name = match parts.as_slice() {
        ["s", id] | ["scl", "fi", id] => (*id).to_owned(),
        ["s", _id, name] | ["scl", "fi", _id, name] => percent_decode(name),
        ["sh", id] | ["sh", id, _] | ["scl", "fo", id] | ["scl", "fo", id, _] => {
            format!("{id}.zip")
        }
        // Something inside a shared folder. Its own name is last; only a
        // file's name has an extension, a folder comes as a zip.
        ["sh", _, _, .., name] | ["scl", "fo", _, _, .., name] => {
            let name = percent_decode(name);
            if name.contains('.') {
                name
            } else {
                name + ".zip"
            }
        }
        _ => return None,
    };
    Some(Link {
        path: parts.join("/"),
        name,
    })
}

/// The link that downloads: the shared link with `dl=1`. Every other pair of
/// its query stays as it is (`rlkey` is the key to the file). Only `raw` goes:
/// next to it Dropbox sends the file without its name.
fn download_link(link: &Link, url: &Url, patches: &PatchSet) -> Result<Url, ExtractError> {
    let mut out = Url::parse(patches.str(ID, "base_url", BASE_URL))
        .map_err(|e| ExtractError::parse(ID, format!("base address: {e}")))?;
    out.set_path(&link.path);
    let mut query = String::new();
    for pair in url.query().unwrap_or_default().split('&') {
        let key = pair.split('=').next().unwrap_or_default();
        if !matches!(key, "" | "dl" | "raw") {
            query.push_str(pair);
            query.push('&');
        }
    }
    query.push_str("dl=1");
    out.set_query(Some(&query));
    Ok(out)
}

/// What the page Dropbox sent instead of a file means. No I/O.
///
/// The pages are built by scripts, so there is no message to read: the title
/// tells most of them apart.
fn page_error(page_url: &Url, page: &str, patches: &PatchSet) -> ExtractError {
    let password = patches.str(ID, "password_path", PASSWORD_PATH);
    if page_url.path().starts_with(password)
        || page.contains(password)
        || embedded_data(page).any(|data| contains(&data, password.as_bytes()))
    {
        return ExtractError::Refused("this Dropbox link is protected by a password".into());
    }
    if page.contains(patches.str(ID, "traffic_text", TRAFFIC_TEXT)) {
        return ExtractError::Refused(
            "this Dropbox link had too many downloads and is switched off for now".into(),
        );
    }
    let title = html::title(page).unwrap_or_default();
    if title.contains(patches.str(ID, "sign_in_title", SIGN_IN_TITLE)) {
        return ExtractError::LoginRequired;
    }
    if GONE_TITLES.iter().any(|gone| title.contains(gone)) {
        return ExtractError::NotFound;
    }
    ExtractError::parse(ID, format!("a page instead of the file: {title:?}"))
}

/// The page's data: base64 text in quotes, in the scripts that fill the page.
fn embedded_data(page: &str) -> impl Iterator<Item = Vec<u8>> {
    page.split('"')
        .filter(|s| s.len() >= 40)
        .filter_map(from_base64)
}

fn contains(data: &[u8], what: &[u8]) -> bool {
    !what.is_empty() && data.windows(what.len()).any(|w| w == what)
}

/// Decodes standard base64. `None` if `s` is anything else.
fn from_base64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() / 4 * 3 + 2);
    let (mut bits, mut held) = (0u32, 0u32);
    for b in s {
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6 | u32::from(value)) & 0xffff;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
        }
    }
    Some(out)
}

impl Extractor for Dropbox {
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
            let link = classify(url).ok_or_else(|| ExtractError::Unsupported(url.clone()))?;
            let download = download_link(&link, url, cx.patches())?;
            // Error pages are told apart by their English title.
            let response = cx
                .get(&download, &[("Accept-Language", "en")])
                .await
                .map_err(refusal)?;
            let header = |name: &str| {
                let value = response.headers().get(name)?;
                Some(String::from_utf8_lossy(value.as_bytes()).into_owned())
            };
            let disposition = header("content-disposition");
            // A shared .html file is HTML as well, but arrives as an attachment.
            if disposition.is_none()
                && header("content-type").is_some_and(|t| t.starts_with("text/html"))
            {
                let (page_url, page) = cx.read_text(response).await?;
                return Err(page_error(&page_url, &page, cx.patches()));
            }
            let name = disposition
                .and_then(|d| name_from_disposition(&d))
                .unwrap_or(link.name);
            // Not the address the reply came from: that one soon expires.
            let mut file = FileInfo::new(ID, name, download, url.clone());
            file.size = response.content_length();
            Ok(Extraction::File(Box::new(file)))
        })
    }
}

/// Gives a refused request its own kind of error where the status says why.
fn refusal(error: ExtractError) -> ExtractError {
    match error.http_status() {
        Some(401) => ExtractError::LoginRequired,
        Some(403 | 404 | 410) => ExtractError::NotFound,
        Some(429) => ExtractError::RateLimited,
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GONE: &str = include_str!("../tests/fixtures/dropbox-gone.html");
    const PASSWORD: &str = include_str!("../tests/fixtures/dropbox-password.html");

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn links_and_their_downloads() {
        for (link, name, download) in [
            (
                "https://www.dropbox.com/scl/fi/abc123/My%20Clip.MP4?rlkey=k1&st=s2&dl=0",
                "My Clip.MP4",
                "https://www.dropbox.com/scl/fi/abc123/My%20Clip.MP4?rlkey=k1&st=s2&dl=1",
            ),
            (
                "https://dropbox.com/scl/fi/abc123/a.pdf?dl=1&rlkey=k1&e=2#page=3",
                "a.pdf",
                "https://www.dropbox.com/scl/fi/abc123/a.pdf?rlkey=k1&e=2&dl=1",
            ),
            (
                "https://www.dropbox.com/scl/fi/abc123/a.pdf?rlkey=k1&raw=1",
                "a.pdf",
                "https://www.dropbox.com/scl/fi/abc123/a.pdf?rlkey=k1&dl=1",
            ),
            (
                "https://www.dropbox.com/e/scl/fi/abc123/a.pdf?rlkey=k1",
                "a.pdf",
                "https://www.dropbox.com/scl/fi/abc123/a.pdf?rlkey=k1&dl=1",
            ),
            (
                "https://www.dropbox.com/s/abc123/caf%C3%A9+1.txt",
                "café+1.txt",
                "https://www.dropbox.com/s/abc123/caf%C3%A9+1.txt?dl=1",
            ),
            (
                "http://www.dropbox.com/s/abc123?dl=0",
                "abc123",
                "https://www.dropbox.com/s/abc123?dl=1",
            ),
            (
                "https://www.dropbox.com/s/raw/abc123/page.html",
                "page.html",
                "https://www.dropbox.com/s/abc123/page.html?dl=1",
            ),
            // Folders.
            (
                "https://www.dropbox.com/sh/abc123/AABkey?dl=0",
                "abc123.zip",
                "https://www.dropbox.com/sh/abc123/AABkey?dl=1",
            ),
            (
                "https://www.dropbox.com/scl/fo/abc123/AAkey?rlkey=k1&dl=0",
                "abc123.zip",
                "https://www.dropbox.com/scl/fo/abc123/AAkey?rlkey=k1&dl=1",
            ),
            (
                "https://www.dropbox.com/scl/fo/abc123/h?rlkey=k1&e=1&st=s2",
                "abc123.zip",
                "https://www.dropbox.com/scl/fo/abc123/h?rlkey=k1&e=1&st=s2&dl=1",
            ),
            // Inside a folder.
            (
                "https://www.dropbox.com/scl/fo/abc123/AAkey/Day%201/a.mp4?rlkey=k1",
                "a.mp4",
                "https://www.dropbox.com/scl/fo/abc123/AAkey/Day%201/a.mp4?rlkey=k1&dl=1",
            ),
            (
                "https://www.dropbox.com/sh/abc123/AABkey/Day%201",
                "Day 1.zip",
                "https://www.dropbox.com/sh/abc123/AABkey/Day%201?dl=1",
            ),
        ] {
            let link = url(link);
            let found = classify(&link).unwrap_or_else(|| panic!("{link}: no match"));
            assert_eq!(found.name, name, "{link}");
            let out = download_link(&found, &link, &PatchSet::new()).expect("download link");
            assert_eq!(out.as_str(), download, "{link}");
        }
    }

    #[test]
    fn links_of_others() {
        for link in [
            "https://www.dropbox.com/",
            "https://www.dropbox.com/home/Photos",
            "https://www.dropbox.com/login",
            "https://www.dropbox.com/s",
            "https://www.dropbox.com/scl/fi",
            "https://www.dropbox.com/t/abc123",
            "https://www.dropbox.com/request/abc123",
            "https://help.dropbox.com/s/abc123/a.txt",
            "https://dl.dropboxusercontent.com/s/abc123/a.txt",
            "https://uc123.dl.dropboxusercontent.com/cd/0/get/abc/file?dl=1",
            "https://dropbox.com.example/s/abc123/a.txt",
        ] {
            assert_eq!(classify(&url(link)), None, "{link}");
        }
    }

    #[test]
    fn pages_instead_of_the_file() {
        let none = PatchSet::new();
        let link = url("https://www.dropbox.com/scl/fi/abc123/a.pdf?dl=1");
        let read = |page: &str| page_error(&link, page, &none);

        assert!(matches!(read(GONE), ExtractError::NotFound));
        for title in ["No Access", "Error"] {
            let page = GONE.replace("Invalid Link", title);
            assert!(matches!(read(&page), ExtractError::NotFound), "{title}");
        }
        assert!(matches!(
            read("<title>Log in to Dropbox</title>"),
            ExtractError::LoginRequired
        ));
        assert!(matches!(
            read("<title>Dropbox - New page</title>"),
            ExtractError::Parse { .. }
        ));
        let traffic = "<title>Dropbox - Error</title> This account's links are \
                       generating too much traffic and have been temporarily disabled!";
        assert!(matches!(read(traffic), ExtractError::Refused(_)));
    }

    #[test]
    fn password_pages() {
        let none = PatchSet::new();
        let link = url("https://www.dropbox.com/scl/fi/abc123/a.pdf?dl=1");
        let form = url("https://www.dropbox.com/sm/password?cont=x");
        for (page_url, page) in [
            (&link, PASSWORD),
            (&link, r#"<a href="/sm/password?content_id=1">"#),
            (&form, "<title>Dropbox</title>"),
        ] {
            let err = page_error(page_url, page, &none);
            assert_eq!(
                err.to_string(),
                "the site refused: this Dropbox link is protected by a password"
            );
        }
    }

    #[test]
    fn base64() {
        assert_eq!(from_base64("Zm9vYmE=").as_deref(), Some(&b"fooba"[..]));
        assert_eq!(from_base64("+/8A").as_deref(), Some(&[0xfb, 0xff, 0][..]));
        assert_eq!(from_base64("not base64"), None);
    }
}
