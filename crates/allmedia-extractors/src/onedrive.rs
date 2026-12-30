//! Files and folders shared from OneDrive and SharePoint. See `docs/extractors/onedrive.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url, host_matches,
    types::{FileInfo, PlaylistEntry},
    util::{percent_decode, text},
};
use serde_json::{Value, json};

use crate::{
    folder::{Contents, Folders, MAX_FILES, Root, playlist},
    github::url_with,
    gitlab::probe,
    names::onedrive as name,
};

const ID: &str = "onedrive";

/// Defaults for values kept in the patch set.
const API_BASE: &str = "https://my.microsoftpersonalcontent.com/_api/v2.0";
const TOKEN_URL: &str = "https://api-badgerp.svc.ms/v1.0/token";
/// The id OneDrive's own web page gives when it asks for a visitor's token.
const APP_ID: &str = "5cbed6ac-a083-4e14-b191-b4ba07653de2";
/// How many things of a folder one reply may hold.
const PAGE_SIZE: &str = "1000";
/// OneDrive's web page, for links to what is inside a shared folder.
const WEB_BASE: &str = "https://onedrive.live.com/";

/// Files and folders anyone with the link can open on OneDrive, and files on
/// SharePoint.
#[derive(Debug, Clone, Copy, Default)]
pub struct OneDrive;

/// What a OneDrive link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A personal share.
    Personal {
        /// The share link as base64url.
        share: String,
        /// One thing in the folder that is shared.
        inside: Option<Item>,
    },
    /// A share on a company's or school's SharePoint: the site's path on its
    /// host, and the token that ends the link.
    Business {
        site: Vec<String>,
        token: String,
    },
    BusinessFolder,
    /// A link that only works for people who can open the file already.
    SignedIn,
    /// Leaves out which site the file is on.
    ShortBusiness,
}

/// A file or a folder on a personal OneDrive.
#[derive(Debug, PartialEq, Eq)]
struct Item {
    drive: String,
    id: String,
}

impl Item {
    /// Ids start with that of the drive: `0123456789ABCDEF!105`.
    fn from_id(id: &str) -> Option<Self> {
        let (drive, number) = id.split_once('!')?;
        let is_id = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
        (is_id(drive) && is_id(number)).then(|| Self {
            drive: drive.to_owned(),
            id: id.to_owned(),
        })
    }
}

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.');
    let parts: Vec<String> = url
        .path_segments()?
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    let query = |name: &str| {
        url.query_pairs()
            .find(|(k, v)| k.eq_ignore_ascii_case(name) && !v.is_empty())
            .map(|(_, v)| v.into_owned())
    };
    let share = || Link::Personal {
        share: base64url(url.as_str().as_bytes()),
        inside: None,
    };
    match host {
        "1drv.ms" => (!parts.is_empty()).then(share),
        "onedrive.live.com" | "photos.onedrive.com" => {
            // Where a short link leads carries that link along, encoded. In
            // a shared folder, `id` is what of it is open.
            if let Some(original) = query("redeem") {
                return Some(Link::Personal {
                    share: to_base64url(&original),
                    inside: query("id").and_then(|id| Item::from_id(&id)),
                });
            }
            let is_share = parts.first().is_some_and(|p| is_kind(p))
                || query("resid").is_some()
                || query("id").is_some();
            is_share.then(share)
        }
        _ if host_matches(url, "sharepoint.com") => business(&parts),
        _ => None,
    }
}

/// `:v:`, `:w:` and so on: the kind of file a share link is for.
fn is_kind(part: &str) -> bool {
    matches!(part.as_bytes(), [b':', k, b':'] if k.is_ascii_alphabetic())
}

fn business(parts: &[&str]) -> Option<Link> {
    let [kind, scope, site @ .., token] = parts else {
        return None;
    };
    if !is_kind(kind) {
        return None;
    }
    if *kind == ":f:" {
        return Some(Link::BusinessFolder);
    }
    // `s` and `t` stand for the folders all sites and all teams are in.
    let root = match *scope {
        "g" => None,
        "s" => Some("sites"),
        "t" => Some("teams"),
        "p" => return Some(Link::ShortBusiness),
        "r" => return Some(Link::SignedIn),
        _ => return None,
    };
    Some(Link::Business {
        site: root
            .into_iter()
            .chain(site.iter().copied())
            .map(str::to_owned)
            .collect(),
        token: (*token).to_owned(),
    })
}

/// Base64 for links: `-` and `_`, no padding.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for i in 0..=chunk.len() {
            let index = (bits >> (18 - 6 * i)) & 63;
            out.push(char::from(ALPHABET[index as usize]));
        }
    }
    out
}

/// Ordinary base64 in the form links use. A `+` in a query reads as a space.
fn to_base64url(text: &str) -> String {
    text.trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' | ' ' => '-',
            '/' => '_',
            c => c,
        })
        .collect()
}

impl Extractor for OneDrive {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn refuses(&self, url: &Url) -> bool {
        matches!(
            classify(url),
            Some(Link::BusinessFolder | Link::ShortBusiness | Link::SignedIn)
        )
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let file = match classify(url) {
                Some(Link::Personal { share, inside }) => {
                    return personal(cx, url, share, inside).await;
                }
                Some(Link::Business { site, token }) => {
                    business_file(cx, url, &site, &token).await?
                }
                Some(Link::BusinessFolder) => {
                    return Err(ExtractError::NotSupported("SharePoint folders"));
                }
                Some(Link::ShortBusiness) => {
                    return Err(ExtractError::NotSupported(
                        "SharePoint links that leave out the site",
                    ));
                }
                Some(Link::SignedIn) => return Err(ExtractError::LoginRequired),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            Ok(Extraction::File(Box::new(file)))
        })
    }
}

/// Personal OneDrive: the shares API, as a visitor without an account.
async fn personal(
    cx: &ExtractCx,
    page: &Url,
    share: String,
    inside: Option<Item>,
) -> Result<Extraction, ExtractError> {
    let visit = Visit {
        cx,
        visitor: format!("Badger {}", visitor_token(cx).await?),
        share,
    };
    let mut item = visit.open().await?;
    // A visitor who has opened a shared folder may see what is in it. The
    // address of a shared file has an id as well, which is its own.
    if let Some(inside) = inside
        && item["folder"].is_object()
        && item["id"] != *inside.id
    {
        item = visit.get(&visit.link(&inside, &[])?).await?;
    }
    if item["package"].is_object() || !item["folder"].is_object() {
        return Ok(Extraction::File(Box::new(from_item(page, &item)?)));
    }
    let id = text(&item["id"]).and_then(|id| Item::from_id(&id));
    let folder = id.ok_or_else(|| ExtractError::parse(ID, "a folder without an id"))?;
    let root = Root {
        page,
        id: folder.id.clone(),
        name: text(&item["name"]),
        folder,
    };
    playlist(&visit, root).await
}

/// A visitor looking at one personal share.
struct Visit<'a> {
    cx: &'a ExtractCx,
    /// The `Authorization` header with the visitor's token.
    visitor: String,
    /// The share link as base64url.
    share: String,
}

impl Visit<'_> {
    /// Opens the share and returns what it is.
    async fn open(&self) -> Result<Value, ExtractError> {
        let base = self.cx.patches().str(ID, name::api_base, API_BASE);
        let share = format!("u!{}", self.share);
        self.get(&url_with(ID, base, &["shares", &share, "driveItem"])?)
            .await
    }

    fn link(&self, item: &Item, rest: &[&str]) -> Result<Url, ExtractError> {
        let base = self.cx.patches().str(ID, name::api_base, API_BASE);
        let mut path = vec!["drives", &item.drive, "items", &item.id];
        path.extend(rest);
        url_with(ID, base, &path)
    }

    async fn get(&self, link: &Url) -> Result<Value, ExtractError> {
        let headers = [
            ("Authorization", self.visitor.as_str()),
            // Without this the visitor has not "opened" the link yet, and the
            // answer is 403.
            ("Prefer", "autoredeem"),
        ];
        let response = self.cx.get_any(link, &headers).await?;
        if let Some(error) = response.status_error() {
            let body = self.cx.read_refusal(response).await;
            return Err(personal_refusal(error.into(), &body));
        }
        let (_, body) = self.cx.read_text(response).await?;
        serde_json::from_str(&body).map_err(|e| ExtractError::parse(ID, e.to_string()))
    }

    /// A link to something in the shared folder. It is of the form OneDrive's
    /// own page has while that is open, so it works in a browser as well.
    fn entry(&self, item: &Item) -> Result<Url, ExtractError> {
        let mut link = Url::parse(WEB_BASE)
            .map_err(|e| ExtractError::parse(ID, format!("web address: {e}")))?;
        let padding = "=".repeat(self.share.len().wrapping_neg() % 4);
        link.query_pairs_mut()
            .append_pair("cid", &item.drive)
            .append_pair("id", &item.id)
            .append_pair("redeem", &format!("{}{padding}", self.share));
        Ok(link)
    }
}

impl Folders for Visit<'_> {
    const ID: &'static str = ID;
    const OTHERS: &'static str = "notebooks and shortcuts";
    type Folder = Item;

    /// The id starts with that of the drive.
    fn key(folder: &Item) -> &str {
        &folder.id
    }

    fn list<'a>(
        &'a self,
        folder: &'a Item,
        room: usize,
    ) -> BoxFuture<'a, Result<Contents<Item>, ExtractError>> {
        Box::pin(async move {
            let mut link = self.link(folder, &["children"])?;
            link.query_pairs_mut()
                .append_pair(
                    "$top",
                    self.cx.patches().str(ID, name::page_size, PAGE_SIZE),
                )
                // Not the names and addresses of the people behind it.
                .append_pair("$select", "id,name,file,folder,package,remoteItem");
            let mut found = Contents::default();
            loop {
                let reply = self.get(&link).await?;
                let items = reply["value"]
                    .as_array()
                    .ok_or_else(|| ExtractError::parse(ID, "a folder without a list"))?;
                for item in items {
                    let id = text(&item["id"]).and_then(|id| Item::from_id(&id));
                    let id = id.ok_or_else(|| ExtractError::parse(ID, "an item without an id"))?;
                    let is = |kind: &str| item[kind].is_object();
                    // A notebook is a folder too, to look at.
                    if is("package") || is("remoteItem") {
                        found.others += 1;
                    } else if is("folder") {
                        found.folders.push(id);
                    } else {
                        let link = self.entry(&id)?;
                        let name = text(&item["name"]);
                        found.files.push(PlaylistEntry::titled(link, name));
                    }
                }
                let Some(next) = next_page(&link, &reply)? else {
                    return Ok(found);
                };
                let rest = found.folders.len() + found.others;
                if found.files.len() >= room || rest >= MAX_FILES || items.is_empty() {
                    found.cut = true;
                    return Ok(found);
                }
                link = next;
            }
        })
    }
}

/// The link to the rest of a list. It gets the visitor's token, so it must
/// lead to where the list came from.
fn next_page(from: &Url, reply: &Value) -> Result<Option<Url>, ExtractError> {
    let next = &reply["@odata.nextLink"];
    if next.is_null() {
        return Ok(None);
    }
    let next = next.as_str().and_then(|next| from.join(next).ok());
    match next.filter(|next| next.origin() == from.origin() && next != from) {
        Some(next) => Ok(Some(next)),
        None => Err(ExtractError::parse(ID, "a list that goes on elsewhere")),
    }
}

/// What the status and the body of a refusal say.
fn personal_refusal(error: ExtractError, body: &str) -> ExtractError {
    match error.http_status() {
        Some(401 | 403) if body.to_ascii_lowercase().contains("password") => {
            ExtractError::Refused("this OneDrive share is protected by a password".into())
        }
        Some(401) => ExtractError::parse(ID, "the visitor token was not accepted"),
        _ => refusal(error),
    }
}

/// The token the site gives any visitor. It names no account.
async fn visitor_token(cx: &ExtractCx) -> Result<String, ExtractError> {
    let address = cx.patches().str(ID, name::token_url, TOKEN_URL);
    let url = Url::parse(address)
        .map_err(|_| ExtractError::parse(ID, format!("bad token link {address}")))?;
    let app = json!({"appId": cx.patches().str(ID, name::app_id, APP_ID)});
    let reply: Value =
        cx.post_json(ID, &url, &[], &app)
            .await
            .map_err(|e| match e.http_status() {
                Some(429) => ExtractError::RateLimited,
                Some(status @ 400..500) => {
                    ExtractError::parse(ID, format!("no visitor token: status {status}"))
                }
                _ => e,
            })?;
    reply["token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ExtractError::parse(ID, "no visitor token in the reply"))
}

fn refusal(error: ExtractError) -> ExtractError {
    match error.http_status() {
        Some(401 | 403) => ExtractError::LoginRequired,
        Some(404 | 410) => ExtractError::NotFound,
        Some(429) => ExtractError::RateLimited,
        _ => error,
    }
}

/// Reads the shares API's description of an item. No I/O.
fn from_item(page: &Url, item: &Value) -> Result<FileInfo, ExtractError> {
    if item["package"].is_object() {
        return Err(ExtractError::NotSupported("OneNote notebooks"));
    }
    let name = item["name"].as_str().filter(|n| !n.is_empty());
    // The link holds a short-lived key of its own, so it needs no headers.
    let link = item["@content.downloadUrl"]
        .as_str()
        .and_then(|u| Url::parse(u).ok());
    let (Some(name), Some(link)) = (name, link) else {
        return Err(ExtractError::parse(ID, "item without a name or a link"));
    };
    let mut file = FileInfo::new(ID, name, link, page.clone());
    file.size = item["size"].as_u64();
    Ok(file)
}

/// SharePoint: the share link itself needs a cookie from its first redirect,
/// but the site's download page takes the link's token and sends the file.
async fn business_file(
    cx: &ExtractCx,
    page: &Url,
    site: &[String],
    token: &str,
) -> Result<FileInfo, ExtractError> {
    let origin = page.origin().ascii_serialization();
    let base = cx.patches().str(ID, name::sharepoint_base, &origin);
    let mut path: Vec<&str> = site.iter().map(String::as_str).collect();
    path.extend(["_layouts", "15", "download.aspx"]);
    let mut link = url_with(ID, base, &path)?;
    link.query_pairs_mut().append_pair("share", token);

    let head = probe(cx, &link).await.map_err(refusal)?;
    // Links that aren't open to anyone lead to a sign-in page.
    if head.is_page {
        return Err(ExtractError::LoginRequired);
    }
    let name = head
        .name
        .ok_or_else(|| ExtractError::parse(ID, "shared file without a name"))?;
    let mut file = FileInfo::new(ID, name, link, page.clone());
    file.size = head.size;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITEM: &str = include_str!("../tests/fixtures/onedrive-item.json");

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn personal_links() {
        for link in [
            "https://1drv.ms/u/s!AbCdEf123?e=abc123",
            "https://1drv.ms/v/c/0123456789abcdef/AbCdEf123?e=abc123",
            "https://onedrive.live.com/redir?resid=0123456789ABCDEF!105&authkey=!AbC",
            "https://onedrive.live.com/?cid=0123456789ABCDEF&id=0123456789ABCDEF%21105&authkey=%21AbC",
            "https://onedrive.live.com/:w:/g/personal/0123456789abcdef/AbCdEf123?e=abc123",
        ] {
            let want = Link::Personal {
                share: base64url(link.as_bytes()),
                inside: None,
            };
            assert_eq!(classify(&url(link)), Some(want), "{link}");
        }
        // Where the first one leads: the short link is what counts.
        let short = "https://1drv.ms/u/s!AbCdEf123?e=abc123";
        let long = "https://photos.onedrive.com/share/0123456789ABCDEF!105?resId=x&redeem=aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFBYkNkRWYxMjM_ZT1hYmMxMjM=";
        assert_eq!(classify(&url(long)), classify(&url(short)));
    }

    #[test]
    fn links_into_a_shared_folder() {
        let short = "https://1drv.ms/f/c/0123456789abcdef/AbCdEf123?e=abc12";
        let redeem = base64url(short.as_bytes());
        let read = |id: &str| {
            let link = format!(
                "https://onedrive.live.com/?cid=0123456789ABCDEF&id={id}&parId=x&redeem={redeem}%3D"
            );
            match classify(&url(&link)) {
                Some(Link::Personal { share, inside }) => {
                    assert_eq!(share, redeem);
                    inside.map(|item| (item.drive, item.id))
                }
                other => panic!("{other:?}"),
            }
        };
        let item = |id: &str| Some(("0123456789ABCDEF".to_owned(), id.to_owned()));
        assert_eq!(
            read("0123456789ABCDEF%21s0a1b2c"),
            item("0123456789ABCDEF!s0a1b2c")
        );
        assert_eq!(read("0123456789ABCDEF!105"), item("0123456789ABCDEF!105"));
        // Not an id: the shared folder itself.
        for id in ["root", "", "0123456789ABCDEF!", "a/../b!1", "a!1/x"] {
            assert_eq!(read(id), None, "{id}");
        }
    }

    #[test]
    fn a_list_goes_on_where_it_began() {
        let from = url("https://api.example/v2.0/drives/a/items/b/children");
        let next = |link: Value| next_page(&from, &json!({"@odata.nextLink": link}));
        assert!(matches!(next(Value::Null), Ok(None)));
        for more in [
            "https://api.example/personal/a?$skiptoken=x",
            "?$skiptoken=x",
        ] {
            let got = next(json!(more));
            assert!(matches!(got, Ok(Some(_))), "{more}: {got:?}");
        }
        for elsewhere in [
            "https://evil.example/v2.0",
            "http://api.example/v2.0",
            "https://api.example:8443/v2.0",
            "//evil.example/v2.0",
            // Round in a circle.
            "",
            from.as_str(),
        ] {
            let got = next(json!(elsewhere));
            assert!(got.is_err(), "{elsewhere}: {got:?}");
        }
    }

    #[test]
    fn business_links() {
        for (link, site) in [
            (
                "https://t-my.sharepoint.com/:v:/g/personal/ann_t_com/EToken_-1?e=x",
                &["personal", "ann_t_com"][..],
            ),
            (
                "https://t.sharepoint.com/:x:/s/team/EToken_-1",
                &["sites", "team"],
            ),
            (
                "https://t.sharepoint.com/:b:/t/team/sub/EToken_-1?e=x",
                &["teams", "team", "sub"],
            ),
            ("https://t.sharepoint.com/:w:/g/EToken_-1", &[]),
        ] {
            assert_eq!(
                classify(&url(link)),
                Some(Link::Business {
                    site: site.iter().map(|s| (*s).to_owned()).collect(),
                    token: "EToken_-1".into()
                }),
                "{link}"
            );
        }
        assert_eq!(
            classify(&url("https://t-my.sharepoint.com/:v:/p/ann/EToken")),
            Some(Link::ShortBusiness)
        );
        assert_eq!(
            classify(&url("https://t.sharepoint.com/:x:/r/sites/a/Docs/b.xlsx")),
            Some(Link::SignedIn)
        );
    }

    #[test]
    fn folders_and_other_links() {
        for link in [
            "https://1drv.ms/f/s!AbCdEf123",
            "https://1drv.ms/f/c/0123456789abcdef/AbCdEf123",
            "https://onedrive.live.com/?id=0123456789ABCDEF%21105&ithint=folder,jpg",
            "https://onedrive.live.com/:f:/g/personal/0123456789abcdef/AbCdEf123",
        ] {
            let got = classify(&url(link));
            assert!(
                matches!(got, Some(Link::Personal { .. })),
                "{link}: {got:?}"
            );
        }
        let link = "https://t.sharepoint.com/:f:/s/team/EToken";
        assert_eq!(classify(&url(link)), Some(Link::BusinessFolder));
        for link in [
            "https://1drv.ms/",
            "https://onedrive.live.com/",
            "https://onedrive.live.com/about/en-us/",
            "https://t.sharepoint.com/sites/team/Docs/a.docx",
            "https://t.sharepoint.com/:x:/s",
            "https://t.sharepoint.com.evil.io/:x:/s/team/EToken",
            "ftp://1drv.ms/u/s!AbCdEf123",
        ] {
            assert_eq!(classify(&url(link)), None, "{link}");
        }
    }

    #[test]
    fn base64() {
        for (bytes, expected) in [
            (&b""[..], ""),
            (b"a", "YQ"),
            (b"ab", "YWI"),
            (b"abc", "YWJj"),
            (b"\xfb\xff\xfe", "-__-"),
        ] {
            assert_eq!(base64url(bytes), expected);
        }
        assert_eq!(to_base64url("+/ /YQ=="), "-_-_YQ");
    }

    #[test]
    fn items() {
        let page = url("https://1drv.ms/u/s!AbCdEf123");
        let read = |json: &str| from_item(&page, &serde_json::from_str(json).expect("json"));

        let file = read(ITEM).expect("file");
        assert_eq!(file.name, "Holiday plan.ts");
        assert_eq!(file.size, Some(469_857_120));
        assert_eq!(file.url.host_str(), Some("my.microsoftpersonalcontent.com"));

        assert!(matches!(
            read(r#"{"name": "Notes", "package": {"type": "oneNote"}}"#),
            Err(ExtractError::NotSupported("OneNote notebooks"))
        ));
        assert!(matches!(
            read(r#"{"name": "a.zip", "file": {}}"#),
            Err(ExtractError::Parse { .. })
        ));
    }
}
