//! MediaFire files and folders. See `docs/extractors/mediafire.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches, html,
    types::{FileInfo, PlaylistEntry},
    util::{self, from_base64, last_segment, query_value, small_number, text},
};
use serde_json::Value;

use crate::{
    folder::{Contents, Folders, MAX_FILES, Root, playlist},
    github::url_with,
    names::mediafire as name,
};

const ID: &str = "mediafire";

/// Defaults for values kept in the patch set.
const BASE: &str = "https://www.mediafire.com";
const BUTTON_ID: &str = "downloadButton";
const ENCODED_ATTR: &str = "data-scrambled-url";
const NAME_CLASS: &str = "dl-btn-label";
const PASSWORD_CLASS: &str = "passwordPrompt";
const ERROR_CLASS: &str = "error_msg_title";
const BLOCKED_CLASS: &str = "errorFileBlocked";
const API_VERSION: &str = "1.5";
/// Entries in one reply about a folder: the most there can be.
const CHUNK_SIZE: &str = "1000";

/// MediaFire files and folders.
#[derive(Debug, Clone, Copy, Default)]
pub struct MediaFire;

/// What a MediaFire link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A file, by its key.
    File(String),
    /// A folder, by its key.
    Folder(String),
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
        ["folder", key, ..] if is_key(key) => {
            // Who opens a folder inside gets its key added after a `#`.
            let inside = url.fragment().filter(|f| f.len() == 13 && is_key(f));
            Some(Link::Folder(inside.unwrap_or(key).to_owned()))
        }
        [] | ["download.php"] => {
            // Old links are the bare key. Files have 11 or 15 characters,
            // folders 13.
            let key = url.query()?;
            match key.len() {
                _ if !is_key(key) => None,
                11 | 15 => Some(Link::File(key.to_owned())),
                13 => Some(Link::Folder(key.to_owned())),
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
                Some(Link::Folder(key)) => return folder(cx, url, key).await,
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let base = cx.patches().str(ID, name::base, BASE);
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
            if let Some(Link::Folder(_)) = classify(&final_url) {
                return Ok(Extraction::Redirect(final_url));
            }
            let file = from_page(url, &page, cx.patches())?;
            Ok(Extraction::File(Box::new(file)))
        })
    }
}

/// A folder, and which kinds of things are in it.
#[derive(Debug)]
struct Folder {
    key: String,
    files: bool,
    folders: bool,
}

impl Folder {
    /// From the site's description of a folder. A kind it doesn't count is
    /// looked for.
    fn from_info(info: &Value) -> Result<Self, ExtractError> {
        let some = |count: &Value| util::number(count) != Some(0);
        Ok(Self {
            key: text(&info["folderkey"])
                .ok_or_else(|| ExtractError::parse(ID, "a folder without a key"))?,
            files: some(&info["file_count"]),
            folders: some(&info["folder_count"]),
        })
    }
}

async fn folder(cx: &ExtractCx, url: &Url, key: String) -> Result<Extraction, ExtractError> {
    let api = Api(cx);
    let reply = api.call("get_info.php", &[("folder_key", &key)]).await?;
    let info = &reply["folder_info"];
    let root = Root {
        page: url,
        name: text(&info["name"]),
        folder: Folder::from_info(info)?,
        id: key,
    };
    playlist(&api, root).await
}

/// The site's public interface. It takes no key for folders that are public.
struct Api<'a>(&'a ExtractCx);

impl Api<'_> {
    async fn call(&self, name: &str, query: &[(&str, &str)]) -> Result<Value, ExtractError> {
        let (cx, patches) = (self.0, self.0.patches());
        let base = patches.str(ID, name::base, BASE);
        let version = patches.str(ID, name::api_version, API_VERSION);
        let mut link = url_with(ID, base, &["api", version, "folder", name])?;
        link.query_pairs_mut()
            .extend_pairs(query)
            .append_pair("response_format", "json");
        let response = cx.get_any(&link, &[]).await?;
        match response.status_error() {
            None => answer(&cx.read_text(response).await?.1, None),
            Some(error) => answer(&cx.read_refusal(response).await, Some(error.into())),
        }
    }

    /// Everything of one kind (`files` or `folders`) in a folder, and whether
    /// there is more. Stops once there are more than `room`.
    async fn content(
        &self,
        folder: &Folder,
        kind: &str,
        room: usize,
    ) -> Result<(Vec<Value>, bool), ExtractError> {
        let mut found = Vec::new();
        for chunk in 1.. {
            let query = [
                ("folder_key", folder.key.as_str()),
                ("content_type", kind),
                ("chunk", &chunk.to_string()),
                (
                    "chunk_size",
                    self.0.patches().str(ID, name::chunk_size, CHUNK_SIZE),
                ),
            ];
            let mut reply = self.call("get_content.php", &query).await?;
            // Not by index, here and in `answer`: to change a value that way
            // panics where the site sends a list instead of an object.
            let entries = reply.pointer_mut(&format!("/folder_content/{kind}"));
            let Some(Value::Array(entries)) = entries.map(Value::take) else {
                return Err(ExtractError::parse(ID, format!("a folder without {kind}")));
            };
            // An empty chunk that announces more would go on for ever.
            let more = reply["folder_content"]["more_chunks"] == "yes" && !entries.is_empty();
            found.extend(entries);
            if !more || found.len() >= room {
                return Ok((found, more));
            }
        }
        unreachable!("the chunks are counted without end")
    }
}

impl Folders for Api<'_> {
    const ID: &'static str = ID;
    const OTHERS: &'static str = "MediaFire items that aren't files";
    type Folder = Folder;

    fn key(folder: &Folder) -> &str {
        &folder.key
    }

    fn list<'a>(
        &'a self,
        folder: &'a Folder,
        room: usize,
    ) -> BoxFuture<'a, Result<Contents<Folder>, ExtractError>> {
        Box::pin(async move {
            let mut found = Contents::default();
            if folder.files {
                let (files, more) = self.content(folder, "files", room).await?;
                found.cut = more;
                for file in &files {
                    let (link, name) = (entry_link(file)?, text(&file["filename"]));
                    found.files.push(PlaylistEntry::titled(link, name));
                }
            }
            if folder.folders {
                if found.files.len() >= room {
                    found.cut = true;
                    return Ok(found);
                }
                let (folders, more) = self.content(folder, "folders", MAX_FILES).await?;
                found.cut |= more;
                for folder in &folders {
                    found.folders.push(Folder::from_info(folder)?);
                }
            }
            Ok(found)
        })
    }
}

/// The page of a file listed in a folder.
fn entry_link(file: &Value) -> Result<Url, ExtractError> {
    let given = util::link(&file["links"]["normal_download"]);
    if let Some(link) = given.filter(|link| matches!(classify(link), Some(Link::File(_)))) {
        return Ok(link);
    }
    let key = text(&file["quickkey"])
        .ok_or_else(|| ExtractError::parse(ID, "a file in the folder has no key"))?;
    url_with(ID, BASE, &["file", &key])
}

/// Reads a reply of the interface. `error` is what its status says, if that
/// is not a success. No I/O.
fn answer(body: &str, error: Option<ExtractError>) -> Result<Value, ExtractError> {
    match error {
        Some(e) if e.http_status() == Some(429) => return Err(ExtractError::RateLimited),
        Some(e) if e.http_status().is_some_and(|s| s >= 500) => return Err(e),
        _ => {}
    }
    let reply = serde_json::from_str::<Value>(body).map(|mut reply| {
        let response = reply.get_mut("response").map(Value::take);
        response.unwrap_or_default()
    });
    let reply = match (reply, error) {
        (Ok(reply), None) if reply["result"] == "Success" => return Ok(reply),
        (Ok(reply), _) if reply["error"].is_number() => reply,
        (_, Some(e)) => return Err(e),
        (Ok(_), None) => return Err(ExtractError::parse(ID, "a reply without a result")),
        (Err(e), None) => return Err(ExtractError::parse(ID, e.to_string())),
    };
    Err(match small_number(&reply["error"]) {
        Some(112) => ExtractError::NotFound,
        // Private, and not shared with whoever asks.
        Some(114) => ExtractError::LoginRequired,
        number => {
            let message = reply["message"].as_str().and_then(plain_text);
            ExtractError::Refused(match (message, number) {
                (Some(message), _) => format!("MediaFire says \"{message}\""),
                (None, Some(number)) => format!("MediaFire answers with error {number}"),
                (None, None) => "MediaFire doesn't open this folder".into(),
            })
        }
    })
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
    query_value(url, "errno")?.parse().ok()
}

/// Why a file that exists is held back, from its error page. `None` if the
/// page is not about such a file.
fn reason_on(page: &str, patches: &PatchSet) -> Option<ExtractError> {
    let blocked = patches.str(ID, name::blocked_class, BLOCKED_CLASS);
    if !html::tags(page, "body")
        .iter()
        .any(|t| has_class(t, blocked))
    {
        return None;
    }
    let heading = text_in(page, patches.str(ID, name::error_class, ERROR_CLASS));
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
    let text: String = html::unescape_text(&text)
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
    let button_id = patches.str(ID, name::button_id, BUTTON_ID);
    let button = html::tags(page, "a")
        .into_iter()
        .find(|t| t.attr("id") == Some(button_id));
    let divs = html::tags(page, "div");
    let by_class = |class: &str| divs.iter().find(|d| has_class(d, class));

    let link = button.as_ref().and_then(|b| {
        // Where the page hides the link, `href` is only a script stub.
        b.attr(patches.str(ID, name::encoded_attr, ENCODED_ATTR))
            .and_then(|text| String::from_utf8(from_base64(text.trim())?).ok())
            .and_then(|link| web_link(&link))
            .or_else(|| web_link(b.attr("href")?))
    });
    let Some(link) = link else {
        if by_class(patches.str(ID, name::password_class, PASSWORD_CLASS)).is_some() {
            return Err(ExtractError::Refused(
                "this MediaFire file is protected by a password".into(),
            ));
        }
        return Err(ExtractError::parse(ID, "no download link on the file page"));
    };

    let shown = by_class(patches.str(ID, name::name_class, NAME_CLASS))
        .and_then(|d| d.attr("title"))
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned);
    let name = shown
        .or_else(|| last_segment(&link))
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
        let folder = |key: &str| Some(Link::Folder(key.into()));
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
                folder("abcde12345fgh"),
            ),
            (
                "https://www.mediafire.com/?abcde12345fgh",
                folder("abcde12345fgh"),
            ),
            // The address while a folder inside is open.
            (
                "https://www.mediafire.com/folder/abcde12345fgh/Stuff#zyxwv98765utr",
                folder("zyxwv98765utr"),
            ),
            (
                "https://www.mediafire.com/folder/abcde12345fgh/Stuff#top",
                folder("abcde12345fgh"),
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
                url: Box::new(url(link)),
                retry_after: None,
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
        // It is text, and read as browsers read that.
        let page = BLOCKED.replace("File Held &amp; Reviewed", "&copy2024 Held a&copy=b");
        assert_eq!(read(&page), says("\u{a9}2024 Held a\u{a9}=b"));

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
}
