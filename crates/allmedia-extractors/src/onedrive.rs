//! Files shared from OneDrive and SharePoint. See `docs/extractors/onedrive.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url, host_matches, types::FileInfo,
};
use serde_json::{Value, json};

use crate::{
    github::{percent_decode, url_with},
    gitlab::probe,
};

const ID: &str = "onedrive";

/// Defaults for values kept in the patch set.
const API_BASE: &str = "https://my.microsoftpersonalcontent.com/_api/v2.0";
const TOKEN_URL: &str = "https://api-badgerp.svc.ms/v1.0/token";
/// The id OneDrive's own web page gives when it asks for a visitor's token.
const APP_ID: &str = "5cbed6ac-a083-4e14-b191-b4ba07653de2";

/// Files anyone with the link can open on OneDrive or SharePoint.
#[derive(Debug, Clone, Copy, Default)]
pub struct OneDrive;

/// What a OneDrive link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A personal share: the share link as base64url.
    Personal(String),
    /// A share on a company's or school's SharePoint: the site's path on its
    /// host, and the token that ends the link.
    Business {
        site: Vec<String>,
        token: String,
    },
    Folder,
    /// A link that only works for people who can open the file already.
    SignedIn,
    /// Leaves out which site the file is on.
    ShortBusiness,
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
    let is_folder = matches!(parts.first(), Some(&":f:"));
    let query = |name: &str| {
        url.query_pairs()
            .find(|(k, v)| k.eq_ignore_ascii_case(name) && !v.is_empty())
            .map(|(_, v)| v.into_owned())
    };
    match host {
        "1drv.ms" => match parts.as_slice() {
            [] => None,
            ["f", ..] => Some(Link::Folder),
            _ => Some(Link::Personal(base64url(url.as_str().as_bytes()))),
        },
        "onedrive.live.com" | "photos.onedrive.com" => {
            if is_folder || query("ithint").is_some_and(|h| h.starts_with("folder")) {
                return Some(Link::Folder);
            }
            // Where a short link leads carries that link along, encoded.
            if let Some(original) = query("redeem") {
                return Some(Link::Personal(to_base64url(&original)));
            }
            let is_share = parts.first().is_some_and(|p| is_kind(p))
                || query("resid").is_some()
                || query("id").is_some();
            is_share.then(|| Link::Personal(base64url(url.as_str().as_bytes())))
        }
        _ if host_matches(url, "sharepoint.com") => business(&parts, is_folder),
        _ => None,
    }
}

/// `:v:`, `:w:` and so on: the kind of file a share link is for.
fn is_kind(part: &str) -> bool {
    matches!(part.as_bytes(), [b':', k, b':'] if k.is_ascii_alphabetic())
}

fn business(parts: &[&str], is_folder: bool) -> Option<Link> {
    let [kind, scope, site @ .., token] = parts else {
        return None;
    };
    if !is_kind(kind) {
        return None;
    }
    if is_folder {
        return Some(Link::Folder);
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

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let file = match classify(url) {
                Some(Link::Personal(share)) => personal_file(cx, url, &share).await?,
                Some(Link::Business { site, token }) => {
                    business_file(cx, url, &site, &token).await?
                }
                Some(Link::Folder) => return Err(ExtractError::NotSupported("OneDrive folders")),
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
async fn personal_file(cx: &ExtractCx, page: &Url, share: &str) -> Result<FileInfo, ExtractError> {
    let token = visitor_token(cx).await?;
    let base = cx.patches().str(ID, "api_base", API_BASE);
    let api = url_with(ID, base, &["shares", &format!("u!{share}"), "driveItem"])?;
    let headers = [
        ("Authorization", format!("Badger {token}")),
        // Without this the visitor has not "opened" the link yet, and the
        // answer is 403.
        ("Prefer", "autoredeem".to_owned()),
    ];
    let headers = headers.each_ref().map(|(k, v)| (*k, v.as_str()));
    let item: Value = cx
        .get_json(ID, &api, &headers)
        .await
        .map_err(|e| match e.http_status() {
            Some(401) => ExtractError::parse(ID, "the visitor token was not accepted"),
            _ => refusal(e),
        })?;
    from_item(page, &item)
}

/// The token the site gives any visitor. It names no account.
async fn visitor_token(cx: &ExtractCx) -> Result<String, ExtractError> {
    let address = cx.patches().str(ID, "token_url", TOKEN_URL);
    let url = Url::parse(address)
        .map_err(|_| ExtractError::parse(ID, format!("bad token link {address}")))?;
    let app = json!({"appId": cx.patches().str(ID, "app_id", APP_ID)});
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
    if item["folder"].is_object() {
        return Err(ExtractError::NotSupported("OneDrive folders"));
    }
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
    let base = cx.patches().str(ID, "sharepoint_base", &origin);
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
            assert_eq!(
                classify(&url(link)),
                Some(Link::Personal(base64url(link.as_bytes()))),
                "{link}"
            );
        }
        // Where the first one leads: the short link is what counts.
        let short = "https://1drv.ms/u/s!AbCdEf123?e=abc123";
        let long = "https://photos.onedrive.com/share/0123456789ABCDEF!105?resId=x&redeem=aHR0cHM6Ly8xZHJ2Lm1zL3UvcyFBYkNkRWYxMjM_ZT1hYmMxMjM=";
        assert_eq!(classify(&url(long)), classify(&url(short)));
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
            "https://onedrive.live.com/?id=0123456789ABCDEF%21105&ithint=folder,jpg",
            "https://onedrive.live.com/:f:/g/personal/0123456789abcdef/AbCdEf123",
            "https://t.sharepoint.com/:f:/s/team/EToken",
        ] {
            assert_eq!(classify(&url(link)), Some(Link::Folder), "{link}");
        }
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
            read(r#"{"name": "Pictures", "folder": {"childCount": 3}}"#),
            Err(ExtractError::NotSupported("OneDrive folders"))
        ));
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
