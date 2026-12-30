//! GitHub releases and their files. See `docs/extractors/github.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url,
    types::{FileInfo, Playlist, PlaylistEntry},
    util::percent_decode,
};
use serde_json::Value;

use crate::{gitlab::probe_file, names::github as name};

const ID: &str = "github";

/// Defaults for values kept in the patch set.
const API_BASE: &str = "https://api.github.com";
const API_VERSION: &str = "2022-11-28";

/// The source archives GitHub makes for every tag.
const ARCHIVES: [&str; 2] = ["zip", "tar.gz"];

/// What [`ExtractError::NotSupported`] calls the pages that are no file, and
/// where the files are.
const REPOSITORIES: &str = "GitHub repositories; open a release and copy the link of a file";
const RELEASE_LISTS: &str = "lists of GitHub releases; open a release and copy the link of a file";
const FOLDERS: &str = "GitHub folders; open a file and copy the link of its Raw button";
const FILE_PAGES: &str = "GitHub file pages; copy the link of the Raw button";
const ISSUES: &str = "GitHub issues and pull requests; copy the link of an attached file";

/// What turns the link of an issue, a pull request or a commit into the link
/// of a file: `/pull/1.patch`.
const EXPORTS: [&str; 3] = [".patch", ".diff", ".json"];

/// First parts of an address that are pages of the site and not accounts, so
/// that `/features/actions` is not called a repository. GitHub publishes no
/// list of them. One that is missing here only gets the wrong name.
const SITE_PAGES: &[&str] = &[
    ".well-known",
    "about",
    "account",
    "advisories",
    "apps",
    "codespaces",
    "collections",
    "contact",
    "copilot",
    "customer-stories",
    "dashboard",
    "education",
    "enterprise",
    "enterprises",
    "events",
    "explore",
    "features",
    "git-guides",
    "github-copilot",
    "issues",
    "login",
    "logout",
    "marketplace",
    "mobile",
    "new",
    "newsletter",
    "nonprofit",
    "notifications",
    "open-source",
    "organizations",
    "orgs",
    "partners",
    "pricing",
    "pulls",
    "readme",
    "resources",
    "search",
    "security",
    "sessions",
    "settings",
    "site",
    "solutions",
    "sponsors",
    "stars",
    "team",
    "topics",
    "trending",
    "trust-center",
    "user-attachments",
    "users",
    "why-github",
];

/// GitHub releases, release assets and source archives.
#[derive(Debug, Clone, Copy, Default)]
pub struct GitHub;

/// What a GitHub link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// The link is the file itself, with this name.
    File(String),
    /// The same for the source of a tag or a branch.
    Archive(String),
    Release(Release),
    /// A page we know but can't download from, and what it is called.
    Page(&'static str),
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
            archive_name(repo, &name.join("/")).map(Link::Archive)
        }
        _ if SITE_PAGES.contains(&owner.as_str()) => None,
        [] => Some(Link::Page(REPOSITORIES)),
        ["releases"] => Some(Link::Page(RELEASE_LISTS)),
        ["tree", ..] => Some(Link::Page(FOLDERS)),
        // With `?raw=true` the site sends the file itself.
        ["blob", ..] if !url.query_pairs().any(|(key, _)| key == "raw") => {
            Some(Link::Page(FILE_PAGES))
        }
        ["issues" | "pulls" | "pull", ..] if !is_export(&rest) => Some(Link::Page(ISSUES)),
        _ => None,
    }
}

/// Whether a path ends as one of [`EXPORTS`].
pub(crate) fn is_export(parts: &[&str]) -> bool {
    parts
        .last()
        .is_some_and(|last| EXPORTS.iter().any(|ext| last.ends_with(ext)))
}

/// `v1.0.zip` in `repo` becomes `repo-v1.0.zip`.
fn archive_name(repo: &str, file: &str) -> Option<String> {
    ARCHIVES.iter().find_map(|ext| {
        let name = file.strip_suffix(ext)?.strip_suffix('.')?;
        (!name.is_empty()).then(|| format!("{repo}-{}.{ext}", name.replace('/', "-")))
    })
}

/// Where to ask for the file behind `url`: the link as it is, unless the
/// patch set names a server that stands in for the site, as the value `name`
/// (`web_base`). Headers that came with a link only go to its own origin, so a
/// `www.` stays too.
pub(crate) fn file_link(
    cx: &ExtractCx,
    extractor: &'static str,
    name: &str,
    url: &Url,
) -> Result<Url, ExtractError> {
    let base = cx.patches().get(extractor, name);
    let Some(base) = base.and_then(Value::as_str) else {
        return Ok(url.clone());
    };
    let mut link = url_with(extractor, base, &[])?;
    link.set_path(url.path());
    link.set_query(url.query());
    Ok(link)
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

    fn refuses(&self, url: &Url) -> bool {
        matches!(classify(url), Some(Link::Page(_)))
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let release = match classify(url) {
                Some(Link::File(name)) => {
                    // The link gives a name whether or not there is a file.
                    let link = file_link(cx, ID, name::web_base, url)?;
                    let head = probe_file(cx, &link).await.map_err(file_refusal)?;
                    let mut file = FileInfo::new(ID, name, url.clone(), url.clone());
                    file.size = head.size;
                    return Ok(Extraction::File(Box::new(file)));
                }
                Some(Link::Archive(name)) => {
                    // GitHub makes the archive before it sends the first byte
                    // of it: half a minute for a large project. The headers
                    // alone come at once, and name no size either way.
                    let link = file_link(cx, ID, name::web_base, url)?;
                    cx.head(&link, &[]).await.map_err(file_refusal)?;
                    let file = FileInfo::new(ID, name, url.clone(), url.clone());
                    return Ok(Extraction::File(Box::new(file)));
                }
                Some(Link::Page(what)) => return Err(ExtractError::NotSupported(what)),
                Some(Link::Release(release)) => release,
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let base = cx.patches().str(ID, name::api_base, API_BASE);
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
                    cx.patches().str(ID, name::api_version, API_VERSION),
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

/// The same for a file. Its server knows no hourly limit, so a 403 is no
/// reason to try again later.
fn file_refusal(error: ExtractError) -> ExtractError {
    match error.http_status() {
        Some(403) => error,
        _ => refusal(error),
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
    let entries = if files.is_empty() {
        let named = |link| {
            let name = match classify(&link) {
                Some(Link::Archive(name)) => Some(name),
                _ => None,
            };
            PlaylistEntry::titled(link, name)
        };
        source_archives(page, tag)?.into_iter().map(named).collect()
    } else {
        let files = files.into_iter();
        files
            .map(|f| PlaylistEntry::titled(f.url, Some(f.name)))
            .collect()
    };
    Ok(Extraction::Playlist(Playlist {
        extractor: ID.into(),
        id: tag.to_owned(),
        title: Some(release_title(repo, release["name"].as_str(), tag)),
        webpage_url: page.clone(),
        entries,
        left_out: vec![],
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
            Link::File(name) | Link::Archive(name) => Some(name),
            Link::Release(_) | Link::Page(_) => None,
        }
    }

    fn tag(link: &str) -> Option<Option<String>> {
        match classify(&url(link))? {
            Link::Release(r) => {
                assert_eq!((r.owner.as_str(), r.repo.as_str()), ("o", "r"));
                Some(r.tag)
            }
            Link::File(_) | Link::Archive(_) | Link::Page(_) => None,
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
    fn pages_that_are_no_file() {
        for (link, what) in [
            ("https://github.com/o/r", REPOSITORIES),
            ("https://www.github.com/o/r/", REPOSITORIES),
            (
                "https://github.com/o/r?tab=readme-ov-file#use",
                REPOSITORIES,
            ),
            ("https://github.com/o/r.git", REPOSITORIES),
            ("https://github.com/o/r/releases", RELEASE_LISTS),
            ("https://github.com/o/r/releases/?page=2", RELEASE_LISTS),
            ("https://github.com/o/r/tree/main", FOLDERS),
            ("https://github.com/o/r/tree/main/docs/old", FOLDERS),
            ("https://github.com/o/r/blob/main/a.zip", FILE_PAGES),
            ("https://github.com/o/r/blob/main/a.zip?plain=1", FILE_PAGES),
            ("https://github.com/o/r/issues", ISSUES),
            ("https://github.com/o/r/issues/1#issuecomment-2", ISSUES),
            ("https://github.com/o/r/pull/1/files", ISSUES),
        ] {
            assert_eq!(classify(&url(link)), Some(Link::Page(what)), "{link}");
        }
    }

    #[test]
    fn other_links_are_left_alone() {
        for link in [
            "https://github.com/",
            "https://github.com/o",
            "https://github.com/features/actions",
            "https://github.com/orgs/o/repositories",
            "https://github.com/topics/rust",
            "https://github.com/advisories/GHSA-jfh8-c2jp-5v3q",
            "https://github.com/enterprises/x",
            "https://github.com/copilot/c",
            "https://github.com/github-copilot/pro",
            "https://github.com/logout/x",
            "https://github.com/nonprofit/x",
            "https://github.com/.well-known/security.txt",
            "https://github.com/user-attachments/assets/0a1b2c3d",
            "https://github.com/user-attachments/files/1/a.zip",
            "https://github.com/o/r/files/1/a.zip",
            "https://github.com/o/r/assets/1/0a1b2c3d",
            "https://github.com/o/r/wiki",
            "https://github.com/o/r/releases/tag/",
            "https://github.com/o/r/releases/download/v1",
            "https://github.com/o/r/blob/main/a.zip?raw=true",
            "https://github.com/o/r/raw/main/a.zip",
            "https://github.com/o/r/pull/1.patch",
            "https://github.com/o/r/pull/1.diff",
            "https://github.com/o/r/pull/1/commits/0a1b2c3.patch",
            "https://github.com/o/r/commit/0a1b2c3.patch",
            "https://github.com/o/r/issues/1.json",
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
                PlaylistEntry::Url { url, title, .. } => {
                    let Some(Link::Archive(name)) = classify(url) else {
                        panic!("expected an archive: {url}");
                    };
                    assert_eq!(title.as_deref(), Some(&*name));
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
