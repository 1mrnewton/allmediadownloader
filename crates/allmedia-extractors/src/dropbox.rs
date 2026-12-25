//! Shared Dropbox links. See `docs/extractors/dropbox.md`.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url};

use crate::gdrive::percent_decode;

const ID: &str = "dropbox";

/// Defaults for values kept in the [`PatchSet`].
const BASE_URL: &str = "https://www.dropbox.com";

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

impl Extractor for Dropbox {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move { Err(ExtractError::Unsupported(url.clone())) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
