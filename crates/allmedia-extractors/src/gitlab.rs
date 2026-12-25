//! gitlab.com releases and their files. See `docs/extractors/gitlab.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url,
    types::{FileInfo, Playlist, PlaylistEntry},
    util::{ext_from_url, link, percent_decode},
};
use serde_json::Value;

use crate::github::{release_title, url_with};

const ID: &str = "gitlab";

/// Defaults for values kept in the patch set.
const API_BASE: &str = "https://gitlab.com/api/v4";
const WEB_BASE: &str = "https://gitlab.com";

const ARCHIVES: [&str; 5] = [".zip", ".tar.gz", ".tar.bz2", ".tar", ".tgz"];

/// gitlab.com releases, release files and source archives. Other GitLab
/// servers can't be told from any other site by their host.
#[derive(Debug, Clone, Copy, Default)]
pub struct GitLab;

/// What a GitLab link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// The link is the file itself, with this name.
    File(String),
    /// The link is the file itself, but only the server knows its name.
    Unnamed,
    Release {
        /// The full path: groups and project, joined with slashes.
        project: String,
        tag: Tag,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum Tag {
    Named(String),
    Latest,
}

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.');
    if !matches!(host, "gitlab.com" | "www.gitlab.com") {
        return None;
    }
    let parts: Vec<String> = url
        .path_segments()?
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    let file = |name: &str| Some(Link::File(name.to_owned()));

    // What a release made by a CI job usually links to.
    if let [
        "api",
        "v4",
        "projects",
        _,
        "packages",
        "generic",
        _,
        _,
        ..,
        name,
    ] = parts.as_slice()
    {
        return file(name);
    }
    if let ["api", "v4", "projects", _, "jobs", job @ ..] = parts.as_slice() {
        return job_file(job, url);
    }
    // Everything before `-` is the project: at least a group and a name.
    let split = parts.iter().position(|p| *p == "-")?;
    let (project, rest) = (&parts[..split], &parts[split + 1..]);
    if let ([], ["project", _id, "uploads", _secret, name]) = (project, rest) {
        return file(name);
    }
    if project.len() < 2 {
        return None;
    }
    match rest {
        ["package_files", _id, "download"] => Some(Link::Unnamed),
        ["jobs", job @ ..] => job_file(job, url),
        ["archive", _reference, .., name]
            if ARCHIVES
                .iter()
                .any(|ext| name.strip_suffix(ext).is_some_and(|n| !n.is_empty())) =>
        {
            file(name)
        }
        ["releases", tag @ ..] => {
            // The file's own path follows `downloads`, and may have folders.
            if let Some(at) = tag.iter().position(|p| *p == "downloads")
                && at > 0
                && at + 1 < tag.len()
            {
                return file(tag[tag.len() - 1]);
            }
            let tag = match tag {
                [] => return None,
                ["permalink", "latest"] => Tag::Latest,
                tag => Tag::Named(tag.join("/")),
            };
            Some(Link::Release {
                project: project.join("/"),
                tag,
            })
        }
        _ => None,
    }
}

/// What a CI job kept, from the part of the link after `jobs`. The website
/// and the API write these links almost alike.
fn job_file(job: &[&str], url: &Url) -> Option<Link> {
    let is_id = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let file = |name: &str| Some(Link::File(name.to_owned()));
    match job {
        // Everything the job kept, in one archive that always has this name.
        // Other kinds of report have names of their own.
        [id, "artifacts"] | [id, "artifacts", "download"] if is_id(id) => {
            if url.query_pairs().any(|(key, _)| key == "file_type") {
                Some(Link::Unnamed)
            } else {
                file("artifacts.zip")
            }
        }
        // The website's pages for looking around in the archive.
        [id, "artifacts", "browse" | "file" | "external_file", ..] if is_id(id) => None,
        [id, "artifacts", .., name] if is_id(id) => file(name),
        // The same by branch or tag, which may have slashes.
        ["artifacts", reference, .., "download"] if !reference.is_empty() => file("artifacts.zip"),
        ["artifacts", rest @ ..] => {
            let raw = rest.iter().position(|p| *p == "raw")?;
            (raw > 0 && raw + 1 < rest.len()).then(|| Link::File(rest[rest.len() - 1].to_owned()))
        }
        _ => None,
    }
}

impl Extractor for GitLab {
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
            let (project, tag) = match classify(url) {
                Some(Link::File(name)) => {
                    let file = FileInfo::new(ID, name, url.clone(), url.clone());
                    return Ok(Extraction::File(Box::new(file)));
                }
                Some(Link::Unnamed) => {
                    let base = cx.patches().str(ID, "web_base", WEB_BASE);
                    let mut link = url_with(ID, base, &[])?;
                    link.set_path(url.path());
                    link.set_query(url.query());
                    let head = probe(cx, &link).await.map_err(refusal)?;
                    // A project closed to visitors sends them to its sign-in page.
                    if head.is_page {
                        return Err(ExtractError::LoginRequired);
                    }
                    let name = head
                        .name
                        .ok_or_else(|| ExtractError::parse(ID, "package file without a name"))?;
                    let mut file = FileInfo::new(ID, name, link, url.clone());
                    file.size = head.size;
                    return Ok(Extraction::File(Box::new(file)));
                }
                Some(Link::Release { project, tag }) => (project, tag),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let base = cx.patches().str(ID, "api_base", API_BASE);
            let mut path = vec!["projects", &project, "releases"];
            match &tag {
                Tag::Named(tag) => path.push(tag),
                Tag::Latest => path.extend(["permalink", "latest"]),
            }
            let api = url_with(ID, base, &path)?;
            let reply: Value = cx.get_json(ID, &api, &[]).await.map_err(refusal)?;
            from_release(url, &project, &reply)
        })
    }
}

fn refusal(error: ExtractError) -> ExtractError {
    match error.http_status() {
        Some(401 | 403) => ExtractError::LoginRequired,
        Some(404) => ExtractError::NotFound,
        Some(429) => ExtractError::RateLimited,
        _ => error,
    }
}

/// What a server says about a file before sending it.
#[derive(Debug, Default)]
pub(crate) struct Head {
    /// From `Content-Disposition`.
    pub name: Option<String>,
    pub size: Option<u64>,
    /// A web page came instead of a file.
    pub is_page: bool,
}

/// Asks for a file's first byte and reads only the headers.
pub(crate) async fn probe(cx: &ExtractCx, url: &Url) -> Result<Head, ExtractError> {
    let response = cx.get(url, &[("Range", "bytes=0-0")]).await?;
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok());
    let name = response
        .headers()
        .get("content-disposition")
        .and_then(|v| attachment_name(v.as_bytes()));
    Ok(Head {
        is_page: name.is_none()
            && header("content-type").is_some_and(|t| t.trim_start().starts_with("text/html")),
        size: match header("content-range") {
            Some(range) => range.rsplit_once('/').and_then(|(_, n)| n.parse().ok()),
            None => response.content_length(),
        },
        name,
    })
}

/// The file name in a `Content-Disposition` header. The encoded form
/// (`filename*=UTF-8''...`) is the exact one when both are there. Some servers
/// put a name in the plain form as raw UTF-8.
fn attachment_name(header: &[u8]) -> Option<String> {
    let header = String::from_utf8_lossy(header);
    let lower = header.to_ascii_lowercase();
    let value = |key: &str| lower.find(key).map(|at| header[at + key.len()..].trim());
    let encoded = value("filename*=").and_then(|v| {
        let v = v.split(';').next()?.trim().trim_matches('"');
        Some(percent_decode(v.splitn(3, '\'').nth(2)?))
    });
    let plain = || {
        let v = value("filename=")?;
        let name = match v.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next()?,
            None => v.split(';').next()?.trim(),
        };
        Some(name.to_owned())
    };
    encoded
        .filter(|n| !n.is_empty())
        .or_else(plain)
        .filter(|n| !n.is_empty())
}

/// Reads the API's description of a release. No I/O.
fn from_release(page: &Url, project: &str, release: &Value) -> Result<Extraction, ExtractError> {
    let tag = release["tag_name"]
        .as_str()
        .ok_or_else(|| ExtractError::parse(ID, "release without a tag"))?;
    let assets = &release["assets"];
    let mut files = assets["links"]
        .as_array()
        .ok_or_else(|| ExtractError::parse(ID, "release without a link list"))?
        .iter()
        // Runbooks are web pages, and images live in a container registry.
        .filter(|l| !matches!(l["link_type"].as_str(), Some("runbook" | "image")))
        .filter(|l| !is_other_scheme(l))
        .map(|l| (l, asset(page, l)))
        // A package is a file whatever its link looks like.
        .filter(|(l, f)| {
            l["link_type"] == "package" || !f.as_ref().is_ok_and(|f| is_web_page(&f.url))
        })
        .map(|(_, f)| f)
        .collect::<Result<Vec<FileInfo>, _>>()?;
    if files.is_empty() {
        files = assets["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| source(page, s))
            .collect::<Result<_, _>>()?;
    }
    match files.len() {
        // The project hides its code, and the release holds nothing else.
        0 => Err(ExtractError::NoMedia(page.clone())),
        1 => Ok(Extraction::File(Box::new(files.remove(0)))),
        _ => {
            let name = project.rsplit('/').next().unwrap_or(project);
            Ok(Extraction::Playlist(Playlist {
                extractor: ID.into(),
                id: tag.to_owned(),
                title: Some(release_title(name, release["name"].as_str(), tag)),
                webpage_url: page.clone(),
                entries: files
                    .into_iter()
                    .map(|f| PlaylistEntry::Url { url: f.url })
                    .collect(),
            }))
        }
    }
}

/// Whether a release link leads somewhere that is not on the web. GitLab
/// also takes `ftp:` links, which cannot be fetched here; the rest of the
/// release still can.
fn is_other_scheme(asset: &Value) -> bool {
    link(&asset["direct_asset_url"]).is_none()
        && asset["url"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .is_some_and(|url| !matches!(url.scheme(), "http" | "https"))
}

fn last_segment(url: &Url) -> Option<String> {
    let last = url.path_segments()?.next_back()?;
    (!last.is_empty()).then(|| percent_decode(last))
}

/// Whether a link on a release plainly leads to a page, such as release notes
/// on the project's own site. Programs often have no extension, so a link
/// without one stays. What GitLab itself holds is a file, even an
/// `index.html`.
fn is_web_page(url: &Url) -> bool {
    if matches!(classify(url), Some(Link::File(_) | Link::Unnamed)) {
        return false;
    }
    url.path().ends_with('/')
        || ext_from_url(url).is_some_and(|ext| {
            matches!(
                ext.as_str(),
                "html" | "htm" | "php" | "asp" | "aspx" | "jsp"
            )
        })
}

/// A link somebody added to the release. Its label can be anything ("Linux,
/// 64 bit"), so the file's name comes from the link where that has one.
fn asset(page: &Url, asset: &Value) -> Result<FileInfo, ExtractError> {
    let url = link(&asset["direct_asset_url"])
        .or_else(|| link(&asset["url"]))
        .ok_or_else(|| ExtractError::parse(ID, "release file without a link"))?;
    let from_link = match classify(&url) {
        Some(Link::File(name)) => Some(name),
        _ => last_segment(&url).filter(|n| n.contains('.')),
    };
    let name = from_link
        .or_else(|| asset["name"].as_str().map(str::to_owned))
        .ok_or_else(|| ExtractError::parse(ID, "release file without a name"))?;
    Ok(FileInfo::new(ID, name, url, page.clone()))
}

fn source(page: &Url, source: &Value) -> Result<FileInfo, ExtractError> {
    link(&source["url"])
        .and_then(|url| Some(FileInfo::new(ID, last_segment(&url)?, url, page.clone())))
        .ok_or_else(|| ExtractError::parse(ID, "source archive without a link"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn direct_links() {
        for (link, name) in [
            (
                "https://gitlab.com/g/p/-/releases/v1/downloads/a.zip",
                "a.zip",
            ),
            (
                "https://gitlab.com/g/p/-/releases/v1/downloads/bin/linux/a%20b",
                "a b",
            ),
            (
                "https://gitlab.com/g/p/-/releases/permalink/latest/downloads/a.zip",
                "a.zip",
            ),
            (
                "https://gitlab.com/g/s/p/-/archive/v1/p-v1.tar.gz",
                "p-v1.tar.gz",
            ),
            (
                "https://gitlab.com/g/p/-/archive/fix/x/p-fix-x.zip?path=docs",
                "p-fix-x.zip",
            ),
            (
                "https://gitlab.com/api/v4/projects/g%2Fp/packages/generic/p/1%2E0/a%2Ezip",
                "a.zip",
            ),
            (
                "https://gitlab.com/-/project/12/uploads/0123abc/a.zip",
                "a.zip",
            ),
            (
                "https://gitlab.com/g/p/-/jobs/123/artifacts/download",
                "artifacts.zip",
            ),
            (
                "https://gitlab.com/g/p/-/jobs/123/artifacts/raw/build/app?inline=false",
                "app",
            ),
            (
                "https://gitlab.com/g/p/-/jobs/artifacts/v1/download?job=build",
                "artifacts.zip",
            ),
            (
                "https://gitlab.com/g/p/-/jobs/artifacts/fix/x/raw/build/app?job=build",
                "app",
            ),
            (
                "https://gitlab.com/api/v4/projects/12/jobs/123/artifacts",
                "artifacts.zip",
            ),
            (
                "https://gitlab.com/api/v4/projects/g%2Fp/jobs/123/artifacts/build/app",
                "app",
            ),
            (
                "https://gitlab.com/api/v4/projects/12/jobs/artifacts/v1/raw/app?job=build",
                "app",
            ),
        ] {
            assert_eq!(
                classify(&url(link)),
                Some(Link::File(name.into())),
                "{link}"
            );
        }
        for link in [
            "https://gitlab.com/g/p/-/package_files/12/download",
            "https://gitlab.com/g/p/-/jobs/123/artifacts/download?file_type=junit",
        ] {
            assert_eq!(classify(&url(link)), Some(Link::Unnamed), "{link}");
        }
    }

    #[test]
    fn release_pages() {
        for (link, project, tag) in [
            ("https://gitlab.com/g/p/-/releases/v1.0", "g/p", "v1.0"),
            (
                "https://gitlab.com/g/s/t/p/-/releases/v1.0/?a=b",
                "g/s/t/p",
                "v1.0",
            ),
            (
                "https://www.gitlab.com/g/p/-/releases/cli%2Fv1",
                "g/p",
                "cli/v1",
            ),
        ] {
            assert_eq!(
                classify(&url(link)),
                Some(Link::Release {
                    project: project.into(),
                    tag: Tag::Named(tag.into())
                }),
                "{link}"
            );
        }
        assert_eq!(
            classify(&url("https://gitlab.com/g/p/-/releases/permalink/latest")),
            Some(Link::Release {
                project: "g/p".into(),
                tag: Tag::Latest
            })
        );
    }

    #[test]
    fn other_links_are_left_alone() {
        for link in [
            "https://gitlab.com/",
            "https://gitlab.com/g/p",
            "https://gitlab.com/g/p/-/releases",
            "https://gitlab.com/p/-/releases/v1",
            "https://gitlab.com/g/p/-/issues/1",
            "https://gitlab.com/g/p/-/blob/main/a.zip",
            "https://gitlab.com/g/p/-/archive/main",
            "https://gitlab.com/g/p/-/package_files/12",
            "https://gitlab.com/g/p/-/jobs/123",
            "https://gitlab.com/g/p/-/jobs/123/artifacts/browse",
            "https://gitlab.com/g/p/-/jobs/123/artifacts/file/build/app",
            "https://gitlab.com/g/p/-/jobs/artifacts/v1/browse?job=build",
            "https://gitlab.com/g/p/-/jobs/artifacts/raw/app",
            "https://gitlab.com/api/v4/projects/12/jobs/123",
            "https://gitlab.example.org/g/p/-/releases/v1",
            "https://about.gitlab.com/g/p/-/releases/v1",
            "ftp://gitlab.com/g/p/-/releases/v1",
        ] {
            assert_eq!(classify(&url(link)), None, "{link}");
        }
    }

    #[test]
    fn names_from_headers() {
        for (header, name) in [
            (
                "attachment; filename=\"a.deb\"; filename*=UTF-8''a%20b.deb",
                Some("a b.deb"),
            ),
            (
                "attachment;filename*=utf-8''C%2Emp4;filename=\"C.mp4\"",
                Some("C.mp4"),
            ),
            ("attachment; filename=\"a; b.zip\"", Some("a; b.zip")),
            ("attachment; FileName=a.zip; x=y", Some("a.zip")),
            ("attachment; filename=\"Übung 1.pdf\"", Some("Übung 1.pdf")),
            ("attachment; filename=\"\"", None),
            ("inline", None),
        ] {
            assert_eq!(
                attachment_name(header.as_bytes()).as_deref(),
                name,
                "{header}"
            );
        }
        // Bytes that aren't UTF-8 don't cost the encoded name.
        let header = b"attachment; filename=\"\xDCbung.pdf\"; filename*=UTF-8''%C3%9Cbung.pdf";
        assert_eq!(attachment_name(header).as_deref(), Some("Übung.pdf"));
    }

    fn read(json: &str) -> Result<Extraction, ExtractError> {
        let page = url("https://gitlab.com/g/p/-/releases/v1");
        from_release(&page, "g/p", &serde_json::from_str(json).expect("json"))
    }

    #[test]
    fn a_label_is_not_a_file_name() {
        let got = read(
            r#"{"tag_name": "v1", "assets": {"sources": [], "links": [
                {"name": "How to run it", "url": "https://example.com/x", "link_type": "runbook"},
                {"name": "Linux, 64 bit", "url": "https://example.com/dl/p-linux.tar.gz",
                 "link_type": "other"}]}}"#,
        );
        let Ok(Extraction::File(file)) = got else {
            panic!("expected a file: {got:?}");
        };
        assert_eq!(file.name, "p-linux.tar.gz");
        assert_eq!(file.url.as_str(), "https://example.com/dl/p-linux.tar.gz");
        assert_eq!(file.size, None);

        // GitLab's own links end in the file's name, with or without a dot.
        let got = read(
            r#"{"tag_name": "v1", "assets": {"sources": [], "links": [
                {"name": "linux/amd64", "link_type": "other",
                 "url": "https://example.com/x",
                 "direct_asset_url":
                    "https://gitlab.com/g/p/-/releases/v1/downloads/bin/app-linux-amd64"}]}}"#,
        );
        let Ok(Extraction::File(file)) = got else {
            panic!("expected a file: {got:?}");
        };
        assert_eq!(file.name, "app-linux-amd64");
    }

    #[test]
    fn links_to_pages_are_not_files() {
        let got = read(
            r#"{"tag_name": "v1", "assets": {
                "sources": [{"format": "zip", "url": "https://gitlab.com/g/p/-/archive/v1/p-v1.zip"}],
                "links": [
                    {"name": "Notes", "url": "https://example.com/index.php?title=1", "link_type": "other"},
                    {"name": "Home", "url": "https://example.com/p/", "link_type": "other"}]}}"#,
        );
        let Ok(Extraction::File(file)) = got else {
            panic!("expected the source: {got:?}");
        };
        assert_eq!(file.name, "p-v1.zip");
        // A file that looks like a page, but is kept by GitLab.
        assert!(!is_web_page(&url(
            "https://gitlab.com/g/p/-/releases/v1/downloads/index.html"
        )));
    }

    #[test]
    fn programs_without_an_extension_are_kept() {
        let base = "https://gitlab.com/api/v4/projects/12/jobs/34/artifacts";
        let names = [
            "build/darwin_amd64/release",
            "build/windows_amd64/release.exe",
            "release",
        ];
        let links: Vec<Value> = names
            .iter()
            .map(|n| {
                let link = format!("{base}/{n}");
                serde_json::json!({"name": "A binary", "url": link, "direct_asset_url": link,
                                   "link_type": "other"})
            })
            .collect();
        let release = serde_json::json!({"tag_name": "v1", "assets": {"links": links}});
        let got = read(&release.to_string());
        let Ok(Extraction::Playlist(list)) = got else {
            panic!("expected a playlist: {got:?}");
        };
        let got: Vec<String> = list
            .entries
            .iter()
            .map(|e| match e {
                PlaylistEntry::Url { url } => url.to_string(),
                other => panic!("expected a link: {other:?}"),
            })
            .collect();
        assert_eq!(got, names.map(|n| format!("{base}/{n}")));
    }

    #[test]
    fn a_package_is_never_a_page() {
        let got = read(
            r#"{"tag_name": "v1", "assets": {
                "sources": [{"format": "zip", "url": "https://gitlab.com/g/p/-/archive/v1/p-v1.zip"}],
                "links": [{"name": "app.deb", "url": "https://example.com/get.php?id=1",
                           "link_type": "package"}]}}"#,
        );
        let Ok(Extraction::File(file)) = got else {
            panic!("expected the package: {got:?}");
        };
        assert_eq!(file.url.as_str(), "https://example.com/get.php?id=1");
    }

    #[test]
    fn web_pages_by_their_link() {
        for (link, page) in [
            ("https://example.com", true),
            ("https://example.com/p/", true),
            ("https://example.com/p/notes.html", true),
            ("https://example.com/index.php?title=1", true),
            ("https://example.com/dl/app-linux-amd64", false),
            ("https://example.com/dl/app.tar.gz", false),
            ("https://gitlab.com/g/p/-/jobs/1/artifacts/download", false),
            (
                "https://gitlab.com/g/p/-/jobs/1/artifacts/raw/index.html",
                false,
            ),
        ] {
            assert_eq!(is_web_page(&url(link)), page, "{link}");
        }
    }

    #[test]
    fn links_off_the_web_are_left_out() {
        let json = r#"{"tag_name": "v1", "assets": {"links": [
            {"name": "old mirror", "url": "ftp://files.example/tool.zip"},
            {"name": "tool", "url": "https://files.example/tool.zip"}
        ]}}"#;
        let Ok(Extraction::File(file)) = read(json) else {
            panic!("expected the one file that can be fetched");
        };
        assert_eq!(file.url.as_str(), "https://files.example/tool.zip");
    }

    #[test]
    fn unusual_replies() {
        let nothing = r#"{"tag_name": "v1", "assets": {"links": []}}"#;
        assert!(matches!(read(nothing), Err(ExtractError::NoMedia(_))));
        for json in [
            "{}",
            r#"{"tag_name": "v1"}"#,
            r#"{"tag_name": "v1", "assets": {"links": [{"name": "a"}]}}"#,
        ] {
            assert!(
                matches!(read(json), Err(ExtractError::Parse { .. })),
                "{json}"
            );
        }
    }
}
