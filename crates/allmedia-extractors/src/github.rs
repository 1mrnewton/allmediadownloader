//! GitHub releases and their files. See `docs/extractors/github.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url,
    types::{FileInfo, Playlist, PlaylistEntry},
};
use serde_json::Value;

const ID: &str = "github";

/// Defaults for values kept in the patch set.
const API_BASE: &str = "https://api.github.com";
const API_VERSION: &str = "2022-11-28";

/// The source archives GitHub makes for every tag.
const ARCHIVES: [&str; 2] = ["zip", "tar.gz"];

/// GitHub releases, release assets and source archives.
#[derive(Debug, Clone, Copy, Default)]
pub struct GitHub;

/// What a GitHub link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// The link is the file itself, with this name.
    File(String),
    Release(Release),
}

/// A release page. Without a tag, the latest one.
#[derive(Debug, PartialEq, Eq)]
struct Release {
    owner: String,
    repo: String,
    tag: Option<String>,
}

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    // Not `host_matches`: gist., api. and raw. are different things.
    let host = url.host_str()?.trim_end_matches('.');
    if !matches!(host, "github.com" | "www.github.com") {
        return None;
    }
    let parts: Vec<String> = url
        .path_segments()?
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let [owner, repo, rest @ ..] = parts.as_slice() else {
        return None;
    };
    let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
    let release = |tag: Option<String>| {
        Some(Link::Release(Release {
            owner: owner.clone(),
            repo: repo.clone(),
            tag,
        }))
    };
    match rest.as_slice() {
        // A tag may hold slashes, so the file is whatever comes last.
        ["releases", "download", _, .., file] | ["releases", "latest", "download", file] => {
            Some(Link::File((*file).to_owned()))
        }
        ["releases", "latest"] => release(None),
        ["releases", "tag", tag @ ..] if !tag.is_empty() => release(Some(tag.join("/"))),
        ["archive", "refs", "tags" | "heads", name @ ..] | ["archive", name @ ..] => {
            archive_name(repo, &name.join("/")).map(Link::File)
        }
        _ => None,
    }
}

/// `v1.0.zip` in `repo` becomes `repo-v1.0.zip`.
fn archive_name(repo: &str, file: &str) -> Option<String> {
    ARCHIVES.iter().find_map(|ext| {
        let name = file.strip_suffix(ext)?.strip_suffix('.')?;
        (!name.is_empty()).then(|| format!("{repo}-{}.{ext}", name.replace('/', "-")))
    })
}

/// Decodes `%2F` and the like in one path segment.
pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let hex = |i: usize| bytes.get(i).and_then(|b| (*b as char).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (hex(i + 1), hex(i + 2))
        {
            out.push((high * 16 + low) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `base` with `segments` added to its path, each one encoded whole (a slash
/// inside a segment stays inside it).
pub(crate) fn url_with(
    extractor: &'static str,
    base: &str,
    segments: &[&str],
) -> Result<Url, ExtractError> {
    let bad = || ExtractError::parse(extractor, format!("bad base link {base}"));
    let mut url = Url::parse(base).map_err(|_| bad())?;
    url.path_segments_mut()
        .map_err(|()| bad())?
        .pop_if_empty()
        .extend(segments);
    Ok(url)
}

impl Extractor for GitHub {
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
            let release = match classify(url) {
                Some(Link::File(name)) => {
                    let file = FileInfo::new(ID, name, url.clone(), url.clone());
                    return Ok(Extraction::File(Box::new(file)));
                }
                Some(Link::Release(release)) => release,
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let base = cx.patches().str(ID, "api_base", API_BASE);
            let mut path = vec!["repos", &release.owner, &release.repo, "releases"];
            match &release.tag {
                Some(tag) => path.extend(["tags", tag.as_str()]),
                None => path.push("latest"),
            }
            let api = url_with(ID, base, &path)?;
            let headers = [
                ("Accept", "application/vnd.github+json"),
                (
                    "X-GitHub-Api-Version",
                    cx.patches().str(ID, "api_version", API_VERSION),
                ),
            ];
            let reply: Value = cx.get_json(ID, &api, &headers).await.map_err(refusal)?;
            from_release(url, &release.repo, &reply)
        })
    }
}

/// What a failed API request means. Without a token GitHub allows 60 requests
/// an hour per address, and answers 403 (sometimes 429) after that.
fn refusal(error: ExtractError) -> ExtractError {
    match error.http_status() {
        Some(403 | 429) => ExtractError::RateLimited,
        Some(404) => ExtractError::NotFound,
        Some(451) => {
            ExtractError::Refused("GitHub took this repository down for legal reasons".into())
        }
        _ => error,
    }
}

/// Reads the API's description of a release. No I/O.
fn from_release(page: &Url, repo: &str, release: &Value) -> Result<Extraction, ExtractError> {
    let tag = release["tag_name"]
        .as_str()
        .ok_or_else(|| ExtractError::parse(ID, "release without a tag"))?;
    let assets = release["assets"]
        .as_array()
        .ok_or_else(|| ExtractError::parse(ID, "release without an asset list"))?;
    // An upload that never finished is listed too, in another state.
    let mut files = assets
        .iter()
        .filter(|a| a["state"].as_str().is_none_or(|s| s == "uploaded"))
        .map(|a| asset(page, a))
        .collect::<Result<Vec<FileInfo>, _>>()?;

    if files.len() == 1 {
        return Ok(Extraction::File(Box::new(files.remove(0))));
    }
    let links = if files.is_empty() {
        source_archives(page, tag)?
    } else {
        files.into_iter().map(|f| f.url).collect()
    };
    Ok(Extraction::Playlist(Playlist {
        extractor: ID.into(),
        id: tag.to_owned(),
        title: Some(release_title(repo, release["name"].as_str(), tag)),
        webpage_url: page.clone(),
        entries: links
            .into_iter()
            .map(|url| PlaylistEntry::Url { url })
            .collect(),
    }))
}

fn asset(page: &Url, asset: &Value) -> Result<FileInfo, ExtractError> {
    let name = asset["name"].as_str().filter(|n| !n.is_empty());
    let url = asset["browser_download_url"]
        .as_str()
        .and_then(|u| Url::parse(u).ok());
    let (Some(name), Some(url)) = (name, url) else {
        return Err(ExtractError::parse(ID, "asset without a name or a link"));
    };
    let mut file = FileInfo::new(ID, name, url, page.clone());
    file.size = asset["size"].as_u64();
    Ok(file)
}

/// The archives of the tag's source. The API names them too, but its links
/// carry no file name and count against the hourly limit, so these are the
/// same archives on the site itself.
fn source_archives(page: &Url, tag: &str) -> Result<Vec<Url>, ExtractError> {
    let parts: Vec<String> = page
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .take(2)
        .map(percent_decode)
        .collect();
    let [owner, repo] = parts.as_slice() else {
        return Err(ExtractError::Unsupported(page.clone()));
    };
    ARCHIVES
        .iter()
        .map(|ext| {
            let file = format!("{tag}.{ext}");
            let mut path = vec![owner.as_str(), repo, "archive", "refs", "tags"];
            path.extend(file.split('/'));
            url_with(ID, "https://github.com", &path)
        })
        .collect()
}

/// Many releases are named only "1.2.0", so the project's name goes in front
/// unless it is there already.
pub(crate) fn release_title(project: &str, name: Option<&str>, tag: &str) -> String {
    let name = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(tag);
    if name.to_lowercase().contains(&project.to_lowercase()) {
        name.to_owned()
    } else {
        format!("{project} {name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn file_name(link: &str) -> Option<String> {
        match classify(&url(link))? {
            Link::File(name) => Some(name),
            Link::Release(_) => None,
        }
    }

    fn tag(link: &str) -> Option<Option<String>> {
        match classify(&url(link))? {
            Link::Release(r) => {
                assert_eq!((r.owner.as_str(), r.repo.as_str()), ("o", "r"));
                Some(r.tag)
            }
            Link::File(_) => None,
        }
    }

    #[test]
    fn direct_links() {
        for (link, name) in [
            (
                "https://github.com/o/r/releases/download/v1/a-1.0.tar.gz",
                "a-1.0.tar.gz",
            ),
            (
                "https://github.com/o/r/releases/download/cli/v1/a%2Bb.zip",
                "a+b.zip",
            ),
            (
                "https://www.github.com/o/r/releases/latest/download/a.zip",
                "a.zip",
            ),
            (
                "https://github.com/o/r/archive/refs/tags/v1.zip",
                "r-v1.zip",
            ),
            (
                "https://github.com/o/r/archive/refs/heads/fix/x.tar.gz",
                "r-fix-x.tar.gz",
            ),
            ("https://github.com/o/r/archive/main.zip", "r-main.zip"),
        ] {
            assert_eq!(file_name(link).as_deref(), Some(name), "{link}");
        }
    }

    #[test]
    fn release_pages() {
        for (link, expected) in [
            ("https://github.com/o/r/releases/latest", None),
            ("https://github.com/o/r/releases/tag/v1.0/", Some("v1.0")),
            (
                "https://github.com/o/r/releases/tag/v1.0?x=1#a",
                Some("v1.0"),
            ),
            (
                "https://github.com/o/r/releases/tag/%40a%2Fb%401",
                Some("@a/b@1"),
            ),
            ("https://github.com/o/r/releases/tag/@a/b@1", Some("@a/b@1")),
        ] {
            assert_eq!(tag(link), Some(expected.map(str::to_owned)), "{link}");
        }
    }

    #[test]
    fn other_links_are_left_alone() {
        for link in [
            "https://github.com/",
            "https://github.com/o/r",
            "https://github.com/o/r/releases",
            "https://github.com/o/r/releases/tag/",
            "https://github.com/o/r/releases/download/v1",
            "https://github.com/o/r/issues/1",
            "https://github.com/o/r/blob/main/a.zip",
            "https://github.com/o/r/raw/main/a.zip",
            "https://github.com/o/r/archive/main.exe",
            "https://github.com/o/r/archive/.zip",
            "https://gist.github.com/o/r/releases/latest",
            "https://api.github.com/repos/o/r/releases/latest",
            "https://github.com.evil.io/o/r/releases/latest",
            "ftp://github.com/o/r/releases/latest",
        ] {
            assert_eq!(classify(&url(link)), None, "{link}");
        }
    }

    #[test]
    fn a_tag_with_a_slash_stays_one_segment() {
        let api = url_with(ID, "http://h/base/", &["tags", "@a/b@1"]).expect("url");
        assert_eq!(api.as_str(), "http://h/base/tags/@a%2Fb@1");
    }

    #[test]
    fn titles() {
        assert_eq!(release_title("rip", Some("1.0"), "v1.0"), "rip 1.0");
        assert_eq!(release_title("rip", Some("Rip 1.0"), "v1.0"), "Rip 1.0");
        assert_eq!(release_title("rip", Some(" "), "v1.0"), "rip v1.0");
        assert_eq!(release_title("rip", None, "v1.0"), "rip v1.0");
    }

    fn read(json: &str) -> Result<Extraction, ExtractError> {
        let page = url("https://github.com/o/r/releases/tag/cli/v1");
        from_release(&page, "r", &serde_json::from_str(json).expect("json"))
    }

    #[test]
    fn a_release_without_files_gives_its_source() {
        let got = read(r#"{"tag_name": "cli/v1", "name": "", "assets": []}"#);
        let Ok(Extraction::Playlist(list)) = got else {
            panic!("expected a playlist: {got:?}");
        };
        assert_eq!(list.title.as_deref(), Some("r cli/v1"));
        let links: Vec<&str> = list
            .entries
            .iter()
            .map(|e| match e {
                PlaylistEntry::Url { url } => {
                    assert!(matches!(classify(url), Some(Link::File(_))));
                    url.as_str()
                }
                PlaylistEntry::Media(_) => panic!("expected links"),
            })
            .collect();
        assert_eq!(
            links,
            [
                "https://github.com/o/r/archive/refs/tags/cli/v1.zip",
                "https://github.com/o/r/archive/refs/tags/cli/v1.tar.gz",
            ]
        );
    }

    #[test]
    fn unfinished_uploads_are_skipped() {
        let got = read(
            r#"{"tag_name": "v1", "assets": [
                {"name": "half.zip", "state": "starter", "size": 0,
                 "browser_download_url": "https://github.com/o/r/releases/download/v1/half.zip"},
                {"name": "whole.zip", "state": "uploaded", "size": 5,
                 "browser_download_url": "https://github.com/o/r/releases/download/v1/whole.zip"}]}"#,
        );
        let Ok(Extraction::File(file)) = got else {
            panic!("expected a file: {got:?}");
        };
        assert_eq!((file.name.as_str(), file.size), ("whole.zip", Some(5)));
    }

    #[test]
    fn an_unknown_reply_is_a_parse_error() {
        for json in [
            "{}",
            r#"{"tag_name": "v1"}"#,
            r#"{"tag_name": "v1", "assets": [{"name": "a.zip"}]}"#,
        ] {
            assert!(
                matches!(read(json), Err(ExtractError::Parse { .. })),
                "{json}"
            );
        }
    }
}
