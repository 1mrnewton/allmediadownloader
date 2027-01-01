//! Shared Google Drive files and folders. See `docs/extractors/gdrive.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches, html,
    types::{FileInfo, PlaylistEntry},
    util::{name_from_disposition, query_value},
};

use crate::{
    folder::{Contents, Folders, MAX_FILES, Root, playlist},
    names::gdrive as name,
};

const ID: &str = "gdrive";

/// Defaults for values kept in the [`PatchSet`].
const DOWNLOAD_URL: &str = "https://drive.usercontent.google.com/download";
const SIGN_IN_HOST: &str = "accounts.google.com";
/// A folder as other sites embed it: a plain page with everything in it.
const FOLDER_URL: &str = "https://drive.google.com/embeddedfolderview";
/// The class of the element around that list, which an empty folder has too.
const FOLDER_LIST: &str = "flip-entries";
const FOLDER_ENTRY: &str = "flip-entry";
const FOLDER_ENTRY_NAME: &str = "flip-entry-title";
/// What a folder's page ends with, if all of it arrived.
const FOLDER_END: &str = "</html>";
const FORM_ID: &str = "download-form";
const QUOTA_TITLE: &str = "Quota exceeded";
const QUOTA_TEXT: &str = "Too many users have viewed or downloaded this file";

const QUOTA_REASON: &str =
    "Google Drive's download limit for this file is used up; try again later";

/// Shared Google Drive files and folders.
#[derive(Debug, Clone, Copy, Default)]
pub struct GoogleDrive;

/// What a Google Drive link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    File(Shared),
    Folder(Shared),
    /// `open?id=`: Google Drive itself finds out which of the two it is.
    Either(Shared),
}

/// How a file or a folder is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shared {
    id: String,
    /// Links to what was shared before late 2021 may carry a second key, and
    /// nothing is found without it.
    resource_key: Option<String>,
}

fn classify(url: &Url) -> Option<Link> {
    if ![
        "drive.google.com",
        "docs.google.com",
        "drive.usercontent.google.com",
    ]
    .iter()
    .any(|host| host_matches(url, host))
    {
        return None;
    }
    let mut parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    // `/a/<company domain>/...` is the same link opened from a work account.
    if parts.len() > 2 && parts[0] == "a" {
        parts.drain(..2);
    }
    // `u/<n>` picks one of the signed-in accounts; it can sit at the start
    // or after the first part (`/file/u/0/d/<id>`).
    if let Some(i) = parts.iter().take(2).position(|p| *p == "u")
        && parts.get(i + 1).is_some_and(|n| is_number(n))
    {
        parts.drain(i..i + 2);
    }
    let shared = |id: &str| {
        is_id(id).then(|| Shared {
            id: id.to_owned(),
            resource_key: query_value(url, "resourcekey"),
        })
    };
    match parts.as_slice() {
        ["file", "d", id] | ["file", "d", id, "view" | "edit" | "preview"] => {
            shared(id).map(Link::File)
        }
        ["uc" | "download"] => shared(&query_value(url, "id")?).map(Link::File),
        ["open"] => shared(&query_value(url, "id")?).map(Link::Either),
        ["drive", "folders", id, ..] | ["drive", "mobile", "folders", id, ..] => {
            shared(id).map(Link::Folder)
        }
        ["folderview" | "embeddedfolderview"] => shared(&query_value(url, "id")?).map(Link::Folder),
        _ => None,
    }
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Ids are 28 characters (older files and folders) or 33 and more.
fn is_id(s: &str) -> bool {
    s.len() >= 20
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Reads the page Google Drive sends instead of a file. For the "can't scan
/// this file for viruses" page: the link its form leads to, and the file name
/// it shows. Every other page is an error. No I/O.
///
/// The size on the page is rounded ("177M"), so it is not read.
fn from_page(
    page_url: &Url,
    page: &str,
    patches: &PatchSet,
) -> Result<(Url, Option<String>), ExtractError> {
    if let Some(form) = element_with_id(page, "form", patches.str(ID, name::form_id, FORM_ID)) {
        let action = html::tags(form, "form")
            .first()
            .and_then(|tag| page_url.join(tag.attr("action")?).ok())
            .ok_or_else(|| ExtractError::parse(ID, "the download form has no address"))?;
        return Ok((
            submitted(action, form),
            text_of(page, "uc-name-size", "</a>"),
        ));
    }
    let title = html::title(page).unwrap_or_default();
    if title.contains(patches.str(ID, name::quota_title, QUOTA_TITLE))
        || page.contains(patches.str(ID, name::quota_text, QUOTA_TEXT))
    {
        return Err(ExtractError::Refused(QUOTA_REASON.into()));
    }
    // Any other error page of this kind states its reason in a caption.
    match text_of(page, "uc-error-caption", "</p>") {
        Some(why) => Err(ExtractError::Refused(why.trim_end_matches('.').to_owned())),
        None => Err(ExtractError::parse(
            ID,
            format!("a page instead of the file: {title:?}"),
        )),
    }
}

/// Where the browser goes when `form` (a GET form) is sent as it is.
fn submitted(mut action: Url, form: &str) -> Url {
    let inputs = html::tags(form, "input");
    action
        .query_pairs_mut()
        .clear()
        .extend_pairs(inputs.iter().filter_map(|input| {
            let hidden = input
                .attr("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("hidden"));
            let name = input.attr("name").filter(|n| hidden && !n.is_empty())?;
            Some((name, input.attr("value").unwrap_or_default()))
        }));
    action
}

/// The source of the first `<name>` element with this `id`, end tag excluded.
fn element_with_id<'a>(page: &'a str, name: &str, id: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    page.match_indices(&open)
        .map(|(start, _)| {
            let rest = &page[start..];
            &rest[..rest.find(&format!("</{name}")).unwrap_or(rest.len())]
        })
        .find(|element| {
            html::tags(element, name)
                .first()
                .is_some_and(|tag| tag.attr("id") == Some(id))
        })
}

/// The text of the element with `class`, up to `end`, without inner tags.
fn text_of(page: &str, class: &str, end: &str) -> Option<String> {
    let rest = &page[page.find(&format!("class=\"{class}\""))?..];
    let rest = &rest[rest.find('>')? + 1..];
    let mut source = &rest[..rest.find(end)?];
    let mut text = String::new();
    while let Some(open) = source.find('<') {
        text.push_str(&source[..open]);
        source = source[open..]
            .find('>')
            .map_or("", |close| &source[open + close + 1..]);
    }
    text.push_str(source);
    let text = html::unescape_text(text.trim()).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

impl Extractor for GoogleDrive {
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
            match classify(url) {
                Some(Link::File(shared)) => file(cx, url, shared).await,
                Some(Link::Folder(shared)) => folder(cx, url, shared).await,
                // Asked for as a file, a folder is not found.
                Some(Link::Either(shared)) => match file(cx, url, shared.clone()).await {
                    Err(ExtractError::NotFound) => folder(cx, url, shared).await,
                    result => result,
                },
                None => Err(ExtractError::Unsupported(url.clone())),
            }
        })
    }
}

async fn file(cx: &ExtractCx, url: &Url, shared: Shared) -> Result<Extraction, ExtractError> {
    let link = download_link(&shared, cx.patches())?;
    let file = match ask(cx, &link).await? {
        Reply::File(file) => file,
        // Too large for Google's virus scan: the page has a link that
        // skips it. That link is checked too, because it can still
        // end at the quota page, which must not be saved as the file.
        Reply::Page(page_url, page) => {
            let (link, shown_name) = from_page(&page_url, &page, cx.patches())?;
            match ask(cx, &link).await? {
                Reply::File(file) => Found {
                    name: file.name.or(shown_name),
                    ..file
                },
                Reply::Page(page_url, page) => {
                    from_page(&page_url, &page, cx.patches())?;
                    return Err(ExtractError::parse(ID, "asked to confirm twice"));
                }
            }
        }
    };
    let name = file.name.unwrap_or(shared.id);
    let mut info = FileInfo::new(ID, name, file.link, url.clone());
    info.size = file.size;
    Ok(Extraction::File(Box::new(info)))
}

/// The link that downloads the file, or leads to a page saying why not.
fn download_link(shared: &Shared, patches: &PatchSet) -> Result<Url, ExtractError> {
    let mut link = Url::parse(patches.str(ID, name::download_url, DOWNLOAD_URL))
        .map_err(|e| ExtractError::parse(ID, format!("download address: {e}")))?;
    link.query_pairs_mut()
        .append_pair("id", &shared.id)
        .append_pair("export", "download")
        .extend_pairs(shared.resource_key.iter().map(|key| ("resourcekey", key)));
    Ok(link)
}

/// A file found behind a link.
struct Found {
    link: Url,
    name: Option<String>,
    size: Option<u64>,
}

enum Reply {
    File(Found),
    /// A page, and the address it came from.
    Page(Url, String),
}

/// Asks for a download link. When a file comes back, only its headers are
/// used: the reply is dropped unread.
async fn ask(cx: &ExtractCx, link: &Url) -> Result<Reply, ExtractError> {
    // The pages are recognised by their English text.
    let response = cx
        .get(link, &[("Accept-Language", "en")])
        .await
        .map_err(refusal)?;
    if is_sign_in(response.url(), cx.patches()) {
        return Err(ExtractError::LoginRequired);
    }
    // A shared .html file is HTML as well; only a file has this header.
    if let Some(value) = response.headers().get("content-disposition") {
        return Ok(Reply::File(Found {
            link: link.clone(),
            name: name_from_disposition(value.as_bytes()),
            size: response.content_length(),
        }));
    }
    let (page_url, page) = cx.read_text(response).await?;
    Ok(Reply::Page(page_url, page))
}

async fn folder(cx: &ExtractCx, url: &Url, shared: Shared) -> Result<Extraction, ExtractError> {
    let root = Root {
        page: url,
        id: shared.id.clone(),
        name: None,
        folder: shared,
    };
    playlist(&Pages(cx), root).await
}

/// Folders read from the page made for embedding them. It takes no key and
/// no script to read.
struct Pages<'a>(&'a ExtractCx);

impl Folders for Pages<'_> {
    const ID: &'static str = ID;
    const OTHERS: &'static str = "Google documents";
    type Folder = Shared;

    /// Not the resource key: some links to a folder have it and some don't.
    fn key(folder: &Shared) -> &str {
        &folder.id
    }

    fn list<'a>(
        &'a self,
        folder: &'a Shared,
        _room: usize,
    ) -> BoxFuture<'a, Result<Contents<Shared>, ExtractError>> {
        Box::pin(async move {
            let cx = self.0;
            let mut link = Url::parse(cx.patches().str(ID, name::folder_url, FOLDER_URL))
                .map_err(|e| ExtractError::parse(ID, format!("folder address: {e}")))?;
            link.query_pairs_mut()
                .append_pair("id", &folder.id)
                .extend_pairs(folder.resource_key.iter().map(|key| ("resourcekey", key)));
            let (page_url, page) =
                cx.get_text(&link, &[])
                    .await
                    .map_err(|e| match e.http_status() {
                        Some(403) => ExtractError::Refused(
                            "Google Drive doesn't show what is in this folder".into(),
                        ),
                        _ => refusal(e),
                    })?;
            if is_sign_in(&page_url, cx.patches()) {
                return Err(ExtractError::LoginRequired);
            }
            from_folder_page(&page, cx.patches())
        })
    }
}

/// Reads a folder's page. No I/O.
fn from_folder_page(page: &str, patches: &PatchSet) -> Result<Contents<Shared>, ExtractError> {
    let class = patches.str(ID, name::folder_list, FOLDER_LIST);
    if !html::tags(page, "div")
        .iter()
        .any(|tag| tag.attr("class") == Some(class))
    {
        return Err(ExtractError::parse(ID, "no list on the folder's page"));
    }
    // There are no further pages: this one holds everything. But of a very
    // long one only the start is read.
    let mut found = Contents {
        name: html::title(page),
        cut: !page.contains(patches.str(ID, name::folder_end, FOLDER_END)),
        ..Contents::default()
    };
    let class = patches.str(ID, name::folder_entry, FOLDER_ENTRY);
    let class = format!("class=\"{class}\"");
    let mut entries: Vec<&str> = page.split(&class).skip(1).collect();
    if found.cut {
        // The last one may have lost its link, or a part of it.
        entries.pop();
    }
    let name_class = patches.str(ID, name::folder_entry_name, FOLDER_ENTRY_NAME);
    for entry in entries {
        let link = html::tags(entry, "a")
            .first()
            .and_then(|tag| Url::parse(tag.attr("href")?).ok())
            .ok_or_else(|| ExtractError::parse(ID, "an entry of the folder has no link"))?;
        match classify(&link) {
            Some(Link::File(_) | Link::Either(_)) if found.files.len() == MAX_FILES => {
                found.cut = true;
                break;
            }
            Some(Link::File(_) | Link::Either(_)) => {
                let name = text_of(entry, name_class, "</div>");
                found.files.push(PlaylistEntry::titled(link, name));
            }
            Some(Link::Folder(folder)) => found.folders.push(folder),
            None => found.others += 1,
        }
    }
    Ok(found)
}

fn is_sign_in(url: &Url, patches: &PatchSet) -> bool {
    url.host_str() == Some(patches.str(ID, name::sign_in_host, SIGN_IN_HOST))
}

/// Gives a refused request its own kind of error where the status says why.
fn refusal(error: ExtractError) -> ExtractError {
    match error.http_status() {
        Some(401) => ExtractError::LoginRequired,
        Some(403) => {
            ExtractError::Refused("Google Drive doesn't let this file be downloaded".into())
        }
        Some(404 | 410) => ExtractError::NotFound,
        Some(429) => ExtractError::RateLimited,
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIRM: &str = include_str!("../tests/fixtures/gdrive-confirm.html");
    const QUOTA: &str = include_str!("../tests/fixtures/gdrive-quota.html");
    const FOLDER: &str = include_str!("../tests/fixtures/gdrive-folder.html");
    const EMPTY: &str = include_str!("../tests/fixtures/gdrive-folder-empty.html");
    const FILE_ID: &str = "1Abc-def_GHIjklMNOpqrSTUvwxYZ0123";

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn shared(resource_key: Option<&str>) -> Shared {
        Shared {
            id: FILE_ID.into(),
            resource_key: resource_key.map(str::to_owned),
        }
    }

    #[test]
    fn file_links() {
        for link in [
            "https://drive.google.com/file/d/{id}/view?usp=sharing",
            "https://drive.google.com/file/d/{id}/edit?pli=1",
            "https://drive.google.com/file/d/{id}/preview",
            "https://drive.google.com/file/d/{id}",
            "https://drive.google.com/file/u/0/d/{id}/view",
            "https://drive.google.com/a/example.com/file/d/{id}/view",
            "https://docs.google.com/file/d/{id}/edit",
            "https://drive.google.com/uc?id={id}",
            "https://drive.google.com/uc?export=download&id={id}",
            "https://drive.google.com/u/1/uc?id={id}&export=download",
            "https://docs.google.com/uc?export=download&id={id}",
            "https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t",
            "http://drive.google.com/uc?id={id}",
        ] {
            let link = link.replace("{id}", FILE_ID);
            let want = Link::File(shared(None));
            assert_eq!(classify(&url(&link)), Some(want), "{link}");
        }
        for link in [
            "https://drive.google.com/open?id={id}",
            "http://drive.google.com/open?id={id}&usp=drive_open",
        ] {
            let link = link.replace("{id}", FILE_ID);
            let want = Link::Either(shared(None));
            assert_eq!(classify(&url(&link)), Some(want), "{link}");
        }
    }

    #[test]
    fn older_links_keep_their_resource_key() {
        let link = url(&format!(
            "https://drive.google.com/file/d/{FILE_ID}/view?usp=sharing&resourcekey=0-AbC_d"
        ));
        assert_eq!(classify(&link), Some(Link::File(shared(Some("0-AbC_d")))));
        let link = url(&format!(
            "https://drive.google.com/drive/folders/{FILE_ID}?resourcekey=0-AbC_d&usp=sharing"
        ));
        let want = Link::Folder(shared(Some("0-AbC_d")));
        assert_eq!(classify(&link), Some(want));
    }

    #[test]
    fn folder_links() {
        for link in [
            "https://drive.google.com/drive/folders/{id}",
            "https://drive.google.com/drive/folders/{id}?usp=sharing",
            "https://drive.google.com/drive/u/0/folders/{id}",
            "https://drive.google.com/drive/mobile/folders/{id}",
            "https://drive.google.com/folderview?id={id}",
            "https://drive.google.com/embeddedfolderview?id={id}#list",
        ] {
            let link = link.replace("{id}", FILE_ID);
            let want = Link::Folder(shared(None));
            assert_eq!(classify(&url(&link)), Some(want), "{link}");
        }
    }

    #[test]
    fn links_of_others() {
        for link in [
            "https://docs.google.com/document/d/{id}/edit",
            "https://docs.google.com/spreadsheets/d/{id}/edit#gid=0",
            "https://docs.google.com/presentation/d/{id}/edit",
            "https://docs.google.com/forms/d/{id}/viewform",
            "https://drive.google.com/",
            "https://drive.google.com/drive/my-drive",
            "https://drive.google.com/open",
            "https://drive.google.com/uc?id=",
            "https://drive.google.com/file/d/short/view",
            "https://drive.google.com/drive/folders/short",
            "https://drive.google.com/folderview?id=",
            "https://drive.google.com.example/file/d/{id}/view",
            "https://www.google.com/file/d/{id}/view",
        ] {
            let link = link.replace("{id}", FILE_ID);
            assert_eq!(classify(&url(&link)), None, "{link}");
        }
    }

    fn read(page: &str, patches: &PatchSet) -> Result<(Url, Option<String>), ExtractError> {
        let page_url = url("https://drive.usercontent.google.com/download?id=1&export=download");
        from_page(&page_url, page, patches)
    }

    #[test]
    fn the_virus_scan_page_leads_to_the_file() {
        let (link, name) = read(CONFIRM, &PatchSet::new()).expect("confirmed link");
        assert_eq!(
            link.as_str(),
            "https://drive.usercontent.google.com/download?id=1SampleSampleSampleSampleSample001\
             &export=download&confirm=t&uuid=00000000-0000-4000-8000-000000000001"
        );
        assert_eq!(name.as_deref(), Some("Field notes & maps.tar.gz"));

        // The name is text, and read as browsers read that.
        let page = CONFIRM.replace("Field notes &amp; maps", "Notes &copy2024 a&copy=b");
        let (same, name) = read(&page, &PatchSet::new()).expect("confirmed link");
        assert_eq!(name.as_deref(), Some("Notes \u{a9}2024 a\u{a9}=b.tar.gz"));
        assert_eq!(same, link);

        // A renamed form can be fixed with a patch, without a rebuild.
        let renamed = CONFIRM.replace("download-form", "dl");
        assert!(read(&renamed, &PatchSet::new()).is_err());
        let mut patches = PatchSet::new();
        patches.set(ID, "form_id", "dl".into());
        assert_eq!(read(&renamed, &patches).expect("patched").0, link);
    }

    #[test]
    fn error_pages() {
        let none = PatchSet::new();
        let reason = |page: &str| match read(page, &none) {
            Err(ExtractError::Refused(why)) => why,
            other => panic!("{other:?}"),
        };
        assert_eq!(reason(QUOTA), QUOTA_REASON);
        // Either sign of the quota page is enough.
        assert_eq!(reason(&QUOTA.replace(QUOTA_TITLE, "Error")), QUOTA_REASON);
        assert_eq!(reason(&QUOTA.replace(QUOTA_TEXT, "")), QUOTA_REASON);
        assert_eq!(
            reason(r#"<p class="uc-error-caption">The owner <b>blocked</b> downloads.</p>"#),
            "The owner blocked downloads"
        );

        let err = read("<title>Something new</title>", &none).expect_err("parse");
        assert!(err.to_string().contains("may need an update"), "{err}");
    }

    #[test]
    fn download_links() {
        let none = PatchSet::new();
        let link = |key| {
            let mut link = shared(key);
            link.id = "1a".into();
            download_link(&link, &none).expect("link").to_string()
        };
        assert_eq!(
            link(None),
            "https://drive.usercontent.google.com/download?id=1a&export=download"
        );
        assert_eq!(
            link(Some("0-k")),
            "https://drive.usercontent.google.com/download?id=1a&export=download&resourcekey=0-k"
        );
    }

    #[test]
    fn a_folder_page() {
        let none = PatchSet::new();
        let found = from_folder_page(FOLDER, &none).expect("folder");
        assert_eq!(found.name.as_deref(), Some("Field notes & maps"));
        let entry = |link: &str, name: &str| {
            let link = format!("https://drive.google.com/file/d/{link}");
            PlaylistEntry::titled(url(&link), Some(name.into()))
        };
        assert_eq!(
            found.files,
            [
                entry(
                    "1SampleSampleSampleSampleSample001/view?usp=drive_web",
                    "notes.txt"
                ),
                entry(
                    "1SampleSampleSampleSampleSample002/view\
                     ?usp=drive_web&resourcekey=0-SampleKey",
                    "map <old>.png"
                ),
            ]
        );
        let folders: Vec<&str> = found.folders.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(folders, ["1SampleSampleSampleSampleSampleSub"]);
        // A document of Google's own is no file.
        assert_eq!((found.others, found.cut), (1, false));

        let empty = from_folder_page(EMPTY, &none).expect("empty folder");
        assert_eq!(empty.name.as_deref(), Some("Nothing yet"));
        assert_eq!(empty.files.len() + empty.folders.len() + empty.others, 0);
    }

    /// Wherever the page breaks off, its list is known not to be all, and no
    /// entry is made up from half a link.
    #[test]
    fn a_folder_page_that_breaks_off() {
        let none = PatchSet::new();
        let whole = from_folder_page(FOLDER, &none).expect("folder").files;
        let start = FOLDER.find("<div class=\"flip-entry\"").expect("entry");
        let end = FOLDER.find("</html>").expect("end");
        let mut most = 0;
        for at in start..end {
            let found = from_folder_page(&FOLDER[..at], &none).expect("folder");
            assert!(found.cut, "{at}");
            assert!(whole.starts_with(&found.files), "{at}: {:?}", found.files);
            most = most.max(found.files.len());
        }
        assert_eq!(most, 1);
    }

    #[test]
    fn folder_pages_that_changed() {
        let none = PatchSet::new();
        let renamed = FOLDER.replace("flip-", "tile-");
        for page in [
            "",
            "<title>Something new</title>",
            renamed.as_str(),
            // Entries without links.
            &FOLDER.replace("<a ", "<b "),
        ] {
            let err = from_folder_page(page, &none).expect_err("parse");
            assert!(err.to_string().contains("may need an update"), "{err}");
        }
        let mut patches = PatchSet::new();
        patches.set(ID, "folder_list", "tile-entries".into());
        patches.set(ID, "folder_entry", "tile-entry".into());
        let found = from_folder_page(&renamed, &patches).expect("patched");
        assert_eq!(found.files.len(), 2);
        // The names are worth less than the list.
        let named = |found: &Contents<Shared>| {
            let files = found.files.iter();
            files
                .filter(|file| matches!(file, PlaylistEntry::Url { title: Some(_), .. }))
                .count()
        };
        assert_eq!(named(&found), 0);
        patches.set(ID, "folder_entry_name", "tile-entry-title".into());
        let found = from_folder_page(&renamed, &patches).expect("patched");
        assert_eq!(named(&found), 2);
    }
}
