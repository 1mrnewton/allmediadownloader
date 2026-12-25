//! Shared Google Drive files. See `docs/extractors/gdrive.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, host_matches, html,
    types::FileInfo,
};

const ID: &str = "gdrive";

/// Defaults for values kept in the [`PatchSet`].
const DOWNLOAD_URL: &str = "https://drive.usercontent.google.com/download";
const SIGN_IN_HOST: &str = "accounts.google.com";
const FORM_ID: &str = "download-form";
const QUOTA_TITLE: &str = "Quota exceeded";
const QUOTA_TEXT: &str = "Too many users have viewed or downloaded this file";

const QUOTA_REASON: &str =
    "Google Drive's download limit for this file is used up; try again later";

/// Shared Google Drive files.
#[derive(Debug, Clone, Copy, Default)]
pub struct GoogleDrive;

/// What a Google Drive link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    File {
        id: String,
        /// Links to files shared before late 2021 may carry a second key,
        /// and the file is not found without it.
        resource_key: Option<String>,
    },
    Folder,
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
    let file = |id: &str| {
        is_file_id(id).then(|| Link::File {
            id: id.to_owned(),
            resource_key: query(url, "resourcekey"),
        })
    };
    match parts.as_slice() {
        ["file", "d", id] | ["file", "d", id, "view" | "edit" | "preview"] => file(id),
        ["open" | "uc" | "download"] => file(&query(url, "id")?),
        ["drive", "folders", _id, ..] | ["drive", "mobile", "folders", _id, ..] => {
            Some(Link::Folder)
        }
        ["folderview" | "embeddedfolderview"] => query(url, "id").map(|_| Link::Folder),
        _ => None,
    }
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// File ids are 28 characters (older files) or 33 and more.
fn is_file_id(s: &str) -> bool {
    s.len() >= 20
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The first non-empty value of query parameter `name`.
fn query(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, v)| k == name && !v.is_empty())
        .map(|(_, v)| v.into_owned())
}

/// The file name in a `Content-Disposition` value. `filename*=UTF-8''...`
/// wins over `filename="..."`, which can't carry every character.
pub(crate) fn name_from_disposition(value: &str) -> Option<String> {
    let mut plain = None;
    for param in params(value) {
        let Some((key, value)) = param.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                let mut parts = value.splitn(3, '\'');
                if let (Some(charset), Some(_language), Some(name)) =
                    (parts.next(), parts.next(), parts.next())
                    && charset.eq_ignore_ascii_case("utf-8")
                    && !name.is_empty()
                {
                    return Some(percent_decode(name));
                }
            }
            "filename" => plain = Some(unquote(value)),
            _ => {}
        }
    }
    plain.filter(|name| !name.is_empty())
}

/// The `;`-separated parts of a header value; a `;` in quotes doesn't split.
fn params(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (i, c) in value.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => {
                out.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&value[start..]);
    out
}

fn unquote(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    out
}

/// Decodes `%XX`; anything else, `+` included, stays as it is.
pub(crate) fn percent_decode(s: &str) -> String {
    let hex = |b: Option<&u8>| b.and_then(|b| char::from(*b).to_digit(16));
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (hex(bytes.get(i + 1)), hex(bytes.get(i + 2)))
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
    if let Some(form) = element_with_id(page, "form", patches.str(ID, "form_id", FORM_ID)) {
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
    if title.contains(patches.str(ID, "quota_title", QUOTA_TITLE))
        || page.contains(patches.str(ID, "quota_text", QUOTA_TEXT))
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
    let text = html::unescape(text.trim()).trim().to_owned();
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
            let (id, resource_key) = match classify(url) {
                Some(Link::File { id, resource_key }) => (id, resource_key),
                Some(Link::Folder) => {
                    return Err(ExtractError::NotSupported("Google Drive folders"));
                }
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            let link = download_link(&id, resource_key.as_deref(), cx.patches())?;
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
            let name = file.name.unwrap_or(id);
            let mut info = FileInfo::new(ID, name, file.link, url.clone());
            info.size = file.size;
            Ok(Extraction::File(Box::new(info)))
        })
    }
}

/// The link that downloads the file, or leads to a page saying why not.
fn download_link(
    id: &str,
    resource_key: Option<&str>,
    patches: &PatchSet,
) -> Result<Url, ExtractError> {
    let mut link = Url::parse(patches.str(ID, "download_url", DOWNLOAD_URL))
        .map_err(|e| ExtractError::parse(ID, format!("download address: {e}")))?;
    link.query_pairs_mut()
        .append_pair("id", id)
        .append_pair("export", "download")
        .extend_pairs(resource_key.map(|key| ("resourcekey", key)));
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
    let host = response.url().host_str();
    if host == Some(cx.patches().str(ID, "sign_in_host", SIGN_IN_HOST)) {
        return Err(ExtractError::LoginRequired);
    }
    // A shared .html file is HTML as well; only a file has this header.
    if let Some(value) = response.headers().get("content-disposition") {
        return Ok(Reply::File(Found {
            link: link.clone(),
            name: name_from_disposition(&String::from_utf8_lossy(value.as_bytes())),
            size: response.content_length(),
        }));
    }
    let (page_url, page) = cx.read_text(response).await?;
    Ok(Reply::Page(page_url, page))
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
    const FILE_ID: &str = "1Abc-def_GHIjklMNOpqrSTUvwxYZ0123";

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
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
            "https://drive.google.com/open?id={id}",
            "https://drive.google.com/uc?id={id}",
            "https://drive.google.com/uc?export=download&id={id}",
            "https://drive.google.com/u/1/uc?id={id}&export=download",
            "https://docs.google.com/uc?export=download&id={id}",
            "https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t",
            "http://drive.google.com/open?id={id}",
        ] {
            let link = link.replace("{id}", FILE_ID);
            let want = Link::File {
                id: FILE_ID.into(),
                resource_key: None,
            };
            assert_eq!(classify(&url(&link)), Some(want), "{link}");
        }
    }

    #[test]
    fn older_links_keep_their_resource_key() {
        let link = url(&format!(
            "https://drive.google.com/file/d/{FILE_ID}/view?usp=sharing&resourcekey=0-AbC_d"
        ));
        let want = Link::File {
            id: FILE_ID.into(),
            resource_key: Some("0-AbC_d".into()),
        };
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
            assert_eq!(classify(&url(&link)), Some(Link::Folder), "{link}");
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
            "https://drive.google.com.example/file/d/{id}/view",
            "https://www.google.com/file/d/{id}/view",
        ] {
            let link = link.replace("{id}", FILE_ID);
            assert_eq!(classify(&url(&link)), None, "{link}");
        }
    }

    #[test]
    fn names_in_headers() {
        for (value, want) in [
            ("attachment; filename=\"spam.txt\"", Some("spam.txt")),
            ("attachment; filename=plain.bin", Some("plain.bin")),
            (
                "attachment; filename=\"a; \\\"b\\\".zip\"",
                Some("a; \"b\".zip"),
            ),
            (
                "attachment; filename=\"caf?.txt\"; filename*=UTF-8''caf%C3%A9%20+1.txt",
                Some("café +1.txt"),
            ),
            (
                "attachment; filename*=latin1''x%E9; filename=\"x.txt\"",
                Some("x.txt"),
            ),
            ("attachment", None),
            ("attachment; filename=\"\"", None),
        ] {
            assert_eq!(name_from_disposition(value).as_deref(), want, "{value}");
        }
        assert_eq!(percent_decode("100%25 é%zz%4"), "100% é%zz%4");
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
        let link = |key| download_link("1a", key, &none).expect("link").to_string();
        assert_eq!(
            link(None),
            "https://drive.usercontent.google.com/download?id=1a&export=download"
        );
        assert_eq!(
            link(Some("0-k")),
            "https://drive.usercontent.google.com/download?id=1a&export=download&resourcekey=0-k"
        );
    }
}
