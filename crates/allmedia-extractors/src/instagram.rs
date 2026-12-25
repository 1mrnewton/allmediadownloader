//! Public Instagram posts and reels. See `docs/extractors/instagram.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, PatchSet, Url, html,
    types::{Author, FileInfo, Format, MediaInfo, Playlist, PlaylistEntry, Thumbnail},
    util::{
        cookies_set_by, ext_from_url, link, new_format, new_media, number, parse_iso_duration,
        text, title_from_text,
    },
};
use serde_json::Value;

const ID: &str = "instagram";

/// Where posts live for people, whatever address the requests go to.
const SITE: &str = "https://www.instagram.com";

/// Defaults for values kept in the [`PatchSet`].
/// The post in the page's data, and inside it what a visitor who is not
/// signed in may see.
const MEDIA_KEY: &str = "xig_polaris_media";
const SHOWN_KEY: &str = "if_not_gated_logged_out";
/// How the page names the view it shows when there is no such post.
const MISSING_MARKER: &str = r#""tracePolicy":"polaris.httpErrorPage""#;
const QUERY_MEDIA_KEY: &str = "xdt_shortcode_media";
const REFERER: &str = "https://www.instagram.com/";
const API_BASE: &str = "https://www.instagram.com";
const POST_PATH: &str = "/p/{shortcode}/";
const QUERY_PATH: &str = "/graphql/query";
/// The site answers its own web app, so the requests look like a browser's.
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// The page request says it is a person opening a link. Without this the
/// site answers with its "not available" view and no post in the page.
const FETCH_MODE_HEADER: &str = "Sec-Fetch-Mode";
const FETCH_MODE: &str = "navigate";
const APP_ID: &str = "936619743392459";
const APP_ID_HEADER: &str = "X-IG-App-ID";
const TOKEN_HEADER: &str = "X-FB-LSD";
const CSRF_HEADER: &str = "X-CSRFToken";
/// The query the site's own post page sends for a shortcode.
const DOC_ID: &str = "8845758582119845";
const QUERY_NAME: &str = "PolarisPostActionLoadPostQueryQuery";
const VARIABLES: &str = r#"{"shortcode":"{shortcode}","fetch_tagged_user_count":null,"hoisted_comment_id":null,"hoisted_reply_id":null}"#;
/// What stands right before each value in the post page.
const TOKEN_MARKER: &str = r#""LSD",[],{"token":""#;
const CSRF_MARKER: &str = r#""csrf_token":""#;
/// Words in the site's refusals that tell one kind from another.
const WAIT_PHRASE: &str = "wait a few minutes";
const MISSING_PHRASE: &str = "not found";
const COUNTRY_PHRASE: &str = "your country";
const LOGIN_PHRASE: &str = "log in";

/// Longest title made from a caption.
const TITLE_CHARS: usize = 80;

/// Public Instagram posts and reels.
#[derive(Debug, Clone, Copy, Default)]
pub struct Instagram;

/// What an Instagram link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    /// A post, reel or video, by its shortcode.
    Post(String),
    /// A share link. The site redirects it to the post.
    Share,
    /// A story or a highlight. The site shows these to signed-in people only.
    Story,
}

/// The kinds of post page: `/p/<code>/`, `/reel/<code>/` and so on.
const POST_KINDS: &[&str] = &["p", "reel", "reels", "tv"];

/// First path segments that are never a user name.
const NOT_USERS: &[&str] = &["share", "stories", "explore", "accounts", "api", "s"];

fn classify(url: &Url) -> Option<Link> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let sub = host
        .strip_suffix("instagram.com")
        .or_else(|| host.strip_suffix("instagr.am"))?;
    // Other subdomains (help, about, business) are different sites.
    if !matches!(sub, "" | "www." | "m.") {
        return None;
    }
    classify_path(url)
}

/// [`classify`] without the look at the host. Also used on the address a
/// share link leads to.
fn classify_path(url: &Url) -> Option<Link> {
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["stories", _, ..] | ["s", _, ..] => Some(Link::Story),
        ["share", _] | ["share", _, _] => Some(Link::Share),
        [kind, code, ..] if POST_KINDS.contains(kind) => shortcode(kind, code),
        [user, kind, code, ..] if POST_KINDS.contains(kind) && is_user(user) => {
            shortcode(kind, code)
        }
        _ => None,
    }
}

fn shortcode(kind: &str, code: &str) -> Option<Link> {
    // `/reels/audio/<id>/` is the page of a sound, not a post.
    let sound_page = kind == "reels" && code == "audio";
    let valid = code
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    (valid && !sound_page).then(|| Link::Post(code.to_owned()))
}

fn is_user(name: &str) -> bool {
    !NOT_USERS.contains(&name)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_'))
}

impl Extractor for Instagram {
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
            let patches = cx.patches();
            let (code, page) = match classify(url) {
                Some(Link::Post(code)) => {
                    let path = patches
                        .str(ID, "post_path", POST_PATH)
                        .replace("{shortcode}", &code);
                    let page = fetch_page(cx, &api_url(patches, &path)?).await?;
                    (code, page)
                }
                Some(Link::Share) => {
                    // The site answers a share link with a redirect to the
                    // post, so the page that arrives is the post's own.
                    let page = fetch_page(cx, &api_url(patches, url.path())?).await?;
                    match classify_path(&page.url) {
                        Some(Link::Post(code)) => (code, page),
                        Some(Link::Story) => return Err(ExtractError::LoginRequired),
                        _ => return Err(ExtractError::Unsupported(page.url)),
                    }
                }
                Some(Link::Story) => return Err(ExtractError::LoginRequired),
                None => return Err(ExtractError::Unsupported(url.clone())),
            };
            // The page carries the post. The query is asked only when it
            // does not.
            if let Some(media) = page_media(&page.body, patches) {
                return from_json(&media, &code, patches);
            }
            if is_missing_view(&page.body, patches) {
                return Err(ExtractError::NotFound);
            }
            let reply = ask(cx, &code, &page).await?;
            from_reply(&reply, &code, patches)
        })
    }
}

/// A fetched page and the cookies its response set.
struct Page {
    /// Where the request ended up after redirects.
    url: Url,
    body: String,
    cookies: Option<String>,
}

async fn fetch_page(cx: &ExtractCx, url: &Url) -> Result<Page, ExtractError> {
    let patches = cx.patches();
    let headers = [
        ("User-Agent", patches.str(ID, "user_agent", USER_AGENT)),
        ("Accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8"),
        ("Accept-Language", "en-US,en;q=0.9"),
        (
            patches.str(ID, "fetch_mode_header", FETCH_MODE_HEADER),
            patches.str(ID, "fetch_mode", FETCH_MODE),
        ),
    ];
    let response = cx
        .get(url, &headers)
        .await
        .map_err(|e| by_status(e, Step::Page))?;
    let cookies = cookies_set_by(response.headers());
    let (url, body) = cx.read_text(response).await?;
    // Whatever was asked for, a visitor the site wants signed in ends up
    // on the sign-in page. Nothing on it belongs to the post.
    if is_login_page(&url) {
        return Err(ExtractError::LoginRequired);
    }
    Ok(Page { url, body, cookies })
}

/// The post as the post page carries it: the value under the media key, in
/// whichever of the page's JSON blocks holds it.
fn page_media(page: &str, patches: &PatchSet) -> Option<Value> {
    let key = patches.str(ID, "media_key", MEDIA_KEY);
    html::scripts(page, "application/json")
        .iter()
        // The page has dozens of these blocks; one names the post.
        .filter(|block| block.contains(key))
        .filter_map(|block| serde_json::from_str::<Value>(block).ok())
        .find_map(|json| find_key(json, key))
}

/// The first value kept under `key`, however deep it sits. The blocks wrap
/// their data in layers that are the web app's business and change freely.
fn find_key(json: Value, key: &str) -> Option<Value> {
    match json {
        Value::Object(mut map) => match map.remove(key) {
            Some(found) => Some(found),
            None => map.into_iter().find_map(|(_, inner)| find_key(inner, key)),
        },
        Value::Array(items) => items.into_iter().find_map(|inner| find_key(inner, key)),
        _ => None,
    }
}

/// Whether the page is the site's "Sorry, this page isn't available" view.
/// It comes with HTTP 200 for a post that does not exist, and names no
/// post at all.
fn is_missing_view(page: &str, patches: &PatchSet) -> bool {
    let marker = patches.str(ID, "missing_marker", MISSING_MARKER);
    !marker.is_empty() && page.contains(marker)
}

/// Reads the post the page carries (see [`page_media`]). No I/O. `asked` is
/// the shortcode of the link.
fn from_json(media: &Value, asked: &str, patches: &PatchSet) -> Result<Extraction, ExtractError> {
    let node = match media.get(patches.str(ID, "shown_key", SHOWN_KEY)) {
        Some(node) if node.is_object() => node,
        // The site knows the post and holds it back from a visitor who is
        // not signed in: it names the post and leaves out what it shows.
        Some(Value::Null) => return Err(ExtractError::LoginRequired),
        None if media.is_null() => return Err(ExtractError::LoginRequired),
        _ => return Err(ExtractError::parse(ID, "no post in the page's data")),
    };
    let post = Post::new(node, asked, patches);

    if let Some(slides) = node["carousel_media"].as_array().filter(|s| !s.is_empty()) {
        return post.carousel(slides).map(Extraction::Playlist);
    }

    let (code, title, page) = (post.code.clone(), post.title.clone(), post.page.clone());
    if let Some(info) = post.video(node, code, title, page) {
        return Ok(Extraction::Media(Box::new(info)));
    }
    if let Some(picture) = picture(node) {
        return Ok(Extraction::File(Box::new(post.file(picture))));
    }
    Err(ExtractError::NoMedia(post.page))
}

/// What every item of a post shares: a carousel's slides carry no caption,
/// account or date of their own.
struct Post<'a> {
    node: &'a Value,
    code: String,
    title: String,
    caption: Option<String>,
    /// The post's page on the site.
    page: Url,
    referer: &'a str,
}

impl<'a> Post<'a> {
    fn new(node: &'a Value, asked: &str, patches: &'a PatchSet) -> Self {
        let code = text(&node["code"]).unwrap_or_else(|| asked.to_owned());
        let caption = text(&node["caption"]["text"]);
        let title = caption
            .as_deref()
            .and_then(|c| title_from_text(c, TITLE_CHARS))
            .or_else(|| text(&node["user"]["username"]).map(|u| format!("{u} on Instagram")))
            .unwrap_or_else(|| format!("Instagram post {code}"));
        // Reels have their own address; everything else is a plain post.
        let kind = match node["product_type"].as_str() {
            Some("clips") => "reel",
            _ => "p",
        };
        let page = page_url(kind, &code);
        Self {
            node,
            code,
            title,
            caption,
            page,
            referer: patches.str(ID, "referer", REFERER),
        }
    }

    /// The video in `item` (the post itself or one slide), if it is one.
    fn video(&self, item: &Value, id: String, title: String, page: Url) -> Option<MediaInfo> {
        let url = item["video_versions"]
            .as_array()?
            .iter()
            .find_map(|version| link(&version["url"]))?;
        let size = |name: &str| number(&item[name]).and_then(|n| u32::try_from(n).ok());
        // The page also carries a DASH manifest (`video_dash_manifest`)
        // with more encodings. Only the video's length is read from it.
        let format = Format {
            width: size("original_width"),
            height: size("original_height"),
            note: (item["has_audio"] == false).then(|| "no sound".to_owned()),
            ..new_format("video", url, "mp4")
        };

        let mut info = new_media(ID, id, title, page, vec![format]);
        info.description = self.caption.clone();
        info.timestamp = number(&self.node["taken_at"]).and_then(|t| i64::try_from(t).ok());
        info.duration_ms = manifest_duration(&item["video_dash_manifest"]);
        info.uploader = self.owner();
        info.thumbnails = covers(item);
        info.http_headers
            .insert("Referer".into(), self.referer.to_owned());
        Some(info)
    }

    /// A post with several slides, in the post's order. Videos come with
    /// everything known about them; pictures are plain links to fetch.
    fn carousel(&self, slides: &[Value]) -> Result<Playlist, ExtractError> {
        let mut entries = Vec::new();
        for (slide, n) in slides.iter().zip(1..) {
            // The slide's number is its place in the post, so it stays the
            // same however many pictures stand before a video.
            let id = format!("{}-{n}", self.code);
            let title = format!("{} ({n})", self.title);
            if let Some(info) = self.video(slide, id, title, self.slide_page(n)) {
                entries.push(PlaylistEntry::Media(Box::new(info)));
            } else if let Some(url) = picture(slide) {
                entries.push(PlaylistEntry::Url { url });
            }
        }
        if entries.is_empty() {
            return Err(ExtractError::NoMedia(self.page.clone()));
        }
        Ok(Playlist {
            extractor: ID.into(),
            id: self.code.clone(),
            title: Some(self.title.clone()),
            webpage_url: self.page.clone(),
            entries,
        })
    }

    /// The site's own link to one slide of a post.
    fn slide_page(&self, n: usize) -> Url {
        let mut page = self.page.clone();
        page.query_pairs_mut()
            .append_pair("img_index", &n.to_string());
        page
    }

    /// A post that is one picture: an ordinary file, named after the post.
    fn file(&self, picture: Url) -> FileInfo {
        let name = format!("{}.{}", self.title, picture_ext(&picture));
        let mut file = FileInfo::new(ID, name, picture, self.page.clone());
        file.http_headers
            .insert("Referer".into(), self.referer.to_owned());
        file
    }

    fn owner(&self) -> Option<Author> {
        let user = &self.node["user"];
        let username = text(&user["username"])?;
        Some(Author {
            name: text(&user["full_name"]).unwrap_or_else(|| username.clone()),
            url: Url::parse(&format!("{SITE}/{username}/")).ok(),
            id: Some(username),
        })
    }
}

/// The picture in `item`. A video has a cover picture in the same places,
/// which is not what was asked for.
fn picture(item: &Value) -> Option<Url> {
    if is_video(item) {
        return None;
    }
    // A picture's candidates come without sizes. The first is the whole
    // picture; the rest, and `display_uri`, are scaled down.
    item["image_versions2"]["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|candidate| link(&candidate["url"]))
        .or_else(|| link(&item["display_uri"]))
}

/// The cover pictures of a video. Unlike a picture's, their candidates
/// carry sizes; whole frames and square cuts are listed together.
fn covers(item: &Value) -> Vec<Thumbnail> {
    let size = |v: &Value| number(v).and_then(|n| u32::try_from(n).ok());
    let listed: Vec<Thumbnail> = item["image_versions2"]["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|candidate| {
            Some(Thumbnail {
                url: link(&candidate["url"])?,
                width: size(&candidate["width"]),
                height: size(&candidate["height"]),
            })
        })
        .collect();
    if !listed.is_empty() {
        return listed;
    }
    link(&item["display_uri"])
        .map(|url| Thumbnail {
            url,
            width: None,
            height: None,
        })
        .into_iter()
        .collect()
}

/// The length of a video in milliseconds. The post does not state it. The
/// DASH manifest it carries does, as an ISO 8601 duration.
fn manifest_duration(manifest: &Value) -> Option<u64> {
    const ATTRIBUTE: &str = "mediaPresentationDuration=\"";
    let manifest = manifest.as_str()?;
    let rest = &manifest[manifest.find(ATTRIBUTE)? + ATTRIBUTE.len()..];
    parse_iso_duration(&rest[..rest.find('"')?])
}

/// Whether `item` is a video, with or without a link to fetch.
fn is_video(item: &Value) -> bool {
    item["media_type"] == 2 || item["video_versions"].is_array()
}

/// Sends the post query for `code` with the keys of `page`. One request:
/// a refusal is final and is not tried again.
async fn ask(cx: &ExtractCx, code: &str, page: &Page) -> Result<Value, ExtractError> {
    let patches = cx.patches();
    let keys = page_keys(&page.body, patches);
    // A patched id wins, then the page's own, then the one built in.
    let app_id = patches
        .get(ID, "app_id")
        .and_then(Value::as_str)
        .or(keys.app_id.as_deref())
        .unwrap_or(APP_ID);
    let referer = page_url("p", code);

    let mut headers = vec![
        ("User-Agent", patches.str(ID, "user_agent", USER_AGENT)),
        ("Accept", "*/*"),
        ("Accept-Language", "en-US,en;q=0.9"),
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("Origin", SITE),
        ("Referer", referer.as_str()),
        ("X-Requested-With", "XMLHttpRequest"),
        (
            "X-FB-Friendly-Name",
            patches.str(ID, "query_name", QUERY_NAME),
        ),
        (patches.str(ID, "app_id_header", APP_ID_HEADER), app_id),
    ];
    if let Some(token) = &keys.token {
        headers.push((patches.str(ID, "token_header", TOKEN_HEADER), token));
    }
    if let Some(csrf) = &keys.csrf {
        headers.push((patches.str(ID, "csrf_header", CSRF_HEADER), csrf));
    }
    if let Some(cookies) = &page.cookies {
        headers.push(("Cookie", cookies));
    }

    let endpoint = api_url(patches, patches.str(ID, "query_path", QUERY_PATH))?;
    let form = query_form(code, keys.token.as_deref(), patches);
    let response = cx
        .post(&endpoint, &headers, form)
        .await
        .map_err(|e| by_status(e, Step::Query))?;
    let (_, body) = cx.read_text(response).await?;
    read_reply(&body)
}

/// An address under the base the requests go to.
fn api_url(patches: &PatchSet, path: &str) -> Result<Url, ExtractError> {
    let base = patches.str(ID, "api_base", API_BASE).trim_end_matches('/');
    Url::parse(&format!("{base}{path}"))
        .map_err(|e| ExtractError::parse(ID, format!("address {base}{path}: {e}")))
}

/// The sign-in page, where the site sends visitors it wants to sign in.
fn is_login_page(url: &Url) -> bool {
    url.path().starts_with("/accounts/login")
}

/// Which of the two requests failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Page,
    Query,
}

/// Sorts a failed request by its HTTP status. The body of such an answer
/// cannot be read, so the status is all there is.
fn by_status(err: ExtractError, step: Step) -> ExtractError {
    match (err.http_status(), step) {
        (Some(404 | 410), Step::Page) => ExtractError::NotFound,
        (Some(404 | 410), Step::Query) => {
            ExtractError::parse(ID, "the post query is no longer at its address")
        }
        // 401 is how "Please wait a few minutes before you try again"
        // arrives for anonymous visitors (seen on 2026-12-25).
        (Some(401 | 429), _) => ExtractError::RateLimited,
        (Some(403), _) => {
            ExtractError::Refused("Instagram turned away a request made without signing in".into())
        }
        _ => err,
    }
}

/// What the post page hands out for the query that follows it.
#[derive(Debug, Default, PartialEq, Eq)]
struct PageKeys {
    /// The page's anti-forgery token. It goes back in a header and in the form.
    token: Option<String>,
    /// The value the site expects back in its CSRF header.
    csrf: Option<String>,
    /// The web app's id, where the page states it.
    app_id: Option<String>,
}

fn page_keys(page: &str, patches: &PatchSet) -> PageKeys {
    let app_id_marker = format!("\"{}\":\"", patches.str(ID, "app_id_header", APP_ID_HEADER));
    PageKeys {
        token: quoted_after(page, patches.str(ID, "token_marker", TOKEN_MARKER)),
        csrf: quoted_after(page, patches.str(ID, "csrf_marker", CSRF_MARKER)),
        app_id: quoted_after(page, &app_id_marker),
    }
}

/// The text between `marker` and the next double quote, if it looks like a
/// plain value (no spaces, no escapes).
fn quoted_after(page: &str, marker: &str) -> Option<String> {
    if marker.is_empty() {
        return None;
    }
    let rest = &page[page.find(marker)? + marker.len()..];
    let value = &rest[..rest.find('"')?];
    let plain = !value.is_empty()
        && value.len() <= 200
        && value.bytes().all(|b| b.is_ascii_graphic() && b != b'\\');
    plain.then(|| value.to_owned())
}

/// The form the post query is sent as.
fn query_form(code: &str, token: Option<&str>, patches: &PatchSet) -> String {
    let variables = patches
        .str(ID, "variables", VARIABLES)
        .replace("{shortcode}", code);
    // A link's query string is encoded the way a form is.
    let mut scratch = page_url("p", code);
    {
        let mut form = scratch.query_pairs_mut();
        form.clear();
        if let Some(token) = token {
            form.append_pair("lsd", token);
        }
        form.append_pair("fb_api_caller_class", "RelayModern")
            .append_pair(
                "fb_api_req_friendly_name",
                patches.str(ID, "query_name", QUERY_NAME),
            )
            .append_pair("variables", &variables)
            .append_pair("server_timestamps", "true")
            .append_pair("doc_id", patches.str(ID, "doc_id", DOC_ID));
    }
    scratch.query().unwrap_or_default().to_owned()
}

/// The answer of the post query as JSON.
fn read_reply(body: &str) -> Result<Value, ExtractError> {
    // Some of the site's answers put a loop statement in front of the JSON.
    let json = body.trim_start();
    let json = json.strip_prefix("for (;;);").unwrap_or(json).trim_start();
    if json.starts_with('<') {
        return Err(ExtractError::parse(
            ID,
            "the post query answered with a web page instead of data",
        ));
    }
    serde_json::from_str(json)
        .map_err(|e| ExtractError::parse(ID, format!("answer of the post query: {e}")))
}

/// Reads the answer of the post query. No I/O. `asked` is the shortcode
/// the query was sent for.
fn from_reply(reply: &Value, asked: &str, patches: &PatchSet) -> Result<Extraction, ExtractError> {
    if let Some(refusal) = refusal(reply, patches) {
        return Err(refusal);
    }
    let key = patches.str(ID, "query_media_key", QUERY_MEDIA_KEY);
    let node = match reply.get("data").and_then(|data| data.get(key)) {
        Some(node) if node.is_object() => node,
        // The query ran and found a post it will not show: a private
        // account, an age limit, or anonymous visitors turned away.
        Some(Value::Null) => return Err(ExtractError::LoginRequired),
        _ => {
            let what = match text(&reply["errors"][0]["message"]) {
                Some(message) => format!("the post query failed: {message}"),
                None => "no post in the answer of the post query".to_owned(),
            };
            return Err(ExtractError::parse(ID, what));
        }
    };
    let post = QueryPost::new(node, asked, patches);

    let slides: Vec<&Value> = node["edge_sidecar_to_children"]["edges"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|edge| &edge["node"])
        .collect();
    if !slides.is_empty() {
        return post.carousel(&slides).map(Extraction::Playlist);
    }

    let (code, title, page) = (post.code.clone(), post.title.clone(), post.page.clone());
    if let Some(info) = post.video(node, code, title, page) {
        return Ok(Extraction::Media(Box::new(info)));
    }
    if let Some(picture) = query_picture(node) {
        return Ok(Extraction::File(Box::new(post.file(picture))));
    }
    Err(ExtractError::NoMedia(post.page))
}

/// The site's own way of saying no: `{"message": "...", "status": "fail"}`.
/// It comes with several HTTP statuses, so the words decide the kind.
fn refusal(reply: &Value, patches: &PatchSet) -> Option<ExtractError> {
    if reply["status"].as_str() != Some("fail") {
        return None;
    }
    let message = text(&reply["message"]).unwrap_or_default();
    let said = message.to_lowercase();
    let says = |name: &str, default: &str| {
        let phrase = patches.str(ID, name, default).to_lowercase();
        !phrase.is_empty() && said.contains(&phrase)
    };
    Some(if says("wait_phrase", WAIT_PHRASE) {
        // Sent with "require_login" as well, but waiting is what helps.
        ExtractError::RateLimited
    } else if says("missing_phrase", MISSING_PHRASE) {
        ExtractError::NotFound
    } else if says("country_phrase", COUNTRY_PHRASE) {
        ExtractError::GeoBlocked
    } else if reply["require_login"] == true || says("login_phrase", LOGIN_PHRASE) {
        ExtractError::LoginRequired
    } else if message.is_empty() {
        ExtractError::Refused("Instagram gave no reason".to_owned())
    } else {
        ExtractError::Refused(message.trim_end_matches('.').to_owned())
    })
}

/// What every item of a post shares: a carousel's slides carry no caption,
/// owner or date of their own.
struct QueryPost<'a> {
    node: &'a Value,
    code: String,
    title: String,
    caption: Option<String>,
    /// The post's page on the site.
    page: Url,
    referer: &'a str,
}

impl<'a> QueryPost<'a> {
    fn new(node: &'a Value, asked: &str, patches: &'a PatchSet) -> Self {
        let code = text(&node["shortcode"]).unwrap_or_else(|| asked.to_owned());
        let caption = text(&node["edge_media_to_caption"]["edges"][0]["node"]["text"]);
        let title = caption
            .as_deref()
            .and_then(|c| title_from_text(c, TITLE_CHARS))
            .or_else(|| text(&node["owner"]["username"]).map(|u| format!("{u} on Instagram")))
            .unwrap_or_else(|| format!("Instagram post {code}"));
        // Reels have their own address; everything else is a plain post.
        let kind = match node["product_type"].as_str() {
            Some("clips") => "reel",
            _ => "p",
        };
        let page = page_url(kind, &code);
        Self {
            node,
            code,
            title,
            caption,
            page,
            referer: patches.str(ID, "referer", REFERER),
        }
    }

    /// The video in `item` (the post itself or one slide), if it is one.
    fn video(&self, item: &Value, id: String, title: String, page: Url) -> Option<MediaInfo> {
        let url = link(&item["video_url"])?;
        let size =
            |name: &str| number(&item["dimensions"][name]).and_then(|n| u32::try_from(n).ok());
        // One progressive file. The reply also carries a DASH manifest
        // (`dash_info`), which is not read yet.
        let format = Format {
            width: size("width"),
            height: size("height"),
            note: (item["has_audio"] == false).then(|| "no sound".to_owned()),
            ..new_format("video", url, "mp4")
        };

        let mut info = new_media(ID, id, title, page, vec![format]);
        info.description = self.caption.clone();
        info.timestamp =
            number(&self.node["taken_at_timestamp"]).and_then(|t| i64::try_from(t).ok());
        info.duration_ms = seconds(&item["video_duration"]).map(|s| (s * 1000.0).round() as u64);
        info.uploader = self.owner();
        info.thumbnails = link(&item["display_url"])
            .map(|url| Thumbnail {
                url,
                width: None,
                height: None,
            })
            .into_iter()
            .collect();
        info.http_headers
            .insert("Referer".into(), self.referer.to_owned());
        Some(info)
    }

    /// A post with several slides, in the post's order. Videos come with
    /// everything known about them; pictures are plain links to fetch.
    fn carousel(&self, slides: &[&Value]) -> Result<Playlist, ExtractError> {
        let mut entries = Vec::new();
        for (slide, n) in slides.iter().zip(1..) {
            // The slide's number is its place in the post, so it stays the
            // same however many pictures stand before a video.
            let id = format!("{}-{n}", self.code);
            let title = format!("{} ({n})", self.title);
            if let Some(info) = self.video(slide, id, title, self.slide_page(n)) {
                entries.push(PlaylistEntry::Media(Box::new(info)));
            } else if let Some(url) = query_picture(slide) {
                entries.push(PlaylistEntry::Url { url });
            }
        }
        if entries.is_empty() {
            return Err(ExtractError::NoMedia(self.page.clone()));
        }
        Ok(Playlist {
            extractor: ID.into(),
            id: self.code.clone(),
            title: Some(self.title.clone()),
            webpage_url: self.page.clone(),
            entries,
        })
    }

    /// The site's own link to one slide of a post.
    fn slide_page(&self, n: usize) -> Url {
        let mut page = self.page.clone();
        page.query_pairs_mut()
            .append_pair("img_index", &n.to_string());
        page
    }

    /// A post that is one picture: an ordinary file, named after the post.
    fn file(&self, picture: Url) -> FileInfo {
        let name = format!("{}.{}", self.title, picture_ext(&picture));
        let mut file = FileInfo::new(ID, name, picture, self.page.clone());
        file.http_headers
            .insert("Referer".into(), self.referer.to_owned());
        file
    }

    fn owner(&self) -> Option<Author> {
        let owner = &self.node["owner"];
        let username = text(&owner["username"])?;
        Some(Author {
            name: text(&owner["full_name"]).unwrap_or_else(|| username.clone()),
            url: Url::parse(&format!("{SITE}/{username}/")).ok(),
            id: Some(username),
        })
    }
}

/// The picture in `item` (the post itself or one slide). A video has a
/// cover picture in the same place, which is not what was asked for.
fn query_picture(item: &Value) -> Option<Url> {
    if item["is_video"] == true {
        return None;
    }
    link(&item["display_url"])
}

/// The picture's extension from its link. The site serves JPEG unless the
/// link says otherwise.
fn picture_ext(picture: &Url) -> String {
    ext_from_url(picture)
        .filter(|ext| matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "heic"))
        .unwrap_or_else(|| "jpg".to_owned())
}

/// The page of a post on the site: `kind` is `p` or `reel`.
fn page_url(kind: &str, code: &str) -> Url {
    Url::parse(&format!("{SITE}/{kind}/{code}/"))
        .or_else(|_| Url::parse(SITE))
        .unwrap_or_else(|_| unreachable!("the site address is a valid link"))
}

/// A length in seconds, which the site writes with fractions.
fn seconds(v: &Value) -> Option<f64> {
    let s = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    (s.is_finite() && s >= 0.0).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::{
        Selection, Selector,
        types::{FormatKind, Protocol},
    };

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    fn post(code: &str) -> Option<Link> {
        Some(Link::Post(code.to_owned()))
    }

    const VIDEO_PAGE: &str = include_str!("../tests/fixtures/instagram-video.html");
    const REEL_PAGE: &str = include_str!("../tests/fixtures/instagram-reel.html");
    const PICTURE_PAGE: &str = include_str!("../tests/fixtures/instagram-picture.html");
    const CAROUSEL_PAGE: &str = include_str!("../tests/fixtures/instagram-carousel.html");
    const GATED_PAGE: &str = include_str!("../tests/fixtures/instagram-gated.html");
    const MISSING_PAGE: &str = include_str!("../tests/fixtures/instagram-missing.html");
    const VIDEO: &str = include_str!("../tests/fixtures/instagram-video.json");
    const REEL: &str = include_str!("../tests/fixtures/instagram-reel.json");
    const PICTURE: &str = include_str!("../tests/fixtures/instagram-picture.json");
    const CAROUSEL: &str = include_str!("../tests/fixtures/instagram-carousel.json");
    const HIDDEN: &str = include_str!("../tests/fixtures/instagram-hidden.json");
    const MISSING: &str = include_str!("../tests/fixtures/instagram-missing.json");
    const PAGE: &str = include_str!("../tests/fixtures/instagram-post.html");

    fn parse(fixture: &str, asked: &str) -> Result<Extraction, ExtractError> {
        let reply: Value = serde_json::from_str(fixture).expect("fixture");
        from_reply(&reply, asked, &PatchSet::new())
    }

    /// Reads a page fixture the way `extract` reads a fetched page.
    fn read(page: &str, asked: &str) -> Result<Extraction, ExtractError> {
        let patches = PatchSet::new();
        let media = page_media(page, &patches).expect("the post in the page");
        from_json(&media, asked, &patches)
    }

    #[test]
    fn links() {
        for (link, want) in [
            (
                "https://www.instagram.com/p/CxAmPlE0001/",
                post("CxAmPlE0001"),
            ),
            ("https://instagram.com/p/CxAmPlE0001", post("CxAmPlE0001")),
            (
                "http://instagram.com/p/CxAmPlE0001/?utm_source=ig_web_copy_link&img_index=2",
                post("CxAmPlE0001"),
            ),
            (
                "https://www.instagram.com/reel/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/reels/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/tv/CxAmPlE0003/",
                post("CxAmPlE0003"),
            ),
            (
                "https://m.instagram.com/reel/Cx-_mPlE002",
                post("Cx-_mPlE002"),
            ),
            (
                "https://www.instagram.com/some.user_1/p/CxAmPlE0001/",
                post("CxAmPlE0001"),
            ),
            (
                "https://www.instagram.com/some.user_1/reel/CxAmPlE0002/",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/p/CxAmPlE0001/embed/captioned/",
                post("CxAmPlE0001"),
            ),
            ("https://instagr.am/p/CxAmPlE0001/", post("CxAmPlE0001")),
            (
                "https://www.instagr.am/reel/CxAmPlE0002",
                post("CxAmPlE0002"),
            ),
            (
                "https://www.instagram.com/share/reel/BAexampleToken",
                Some(Link::Share),
            ),
            (
                "https://www.instagram.com/share/p/BAexampleToken/",
                Some(Link::Share),
            ),
            (
                "https://www.instagram.com/share/BAexampleToken",
                Some(Link::Share),
            ),
            // Profiles, tags, explore and the rest belong to nobody here.
            ("https://www.instagram.com/some.user_1/", None),
            ("https://www.instagram.com/some.user_1/reels/", None),
            ("https://www.instagram.com/explore/tags/sunset/", None),
            ("https://www.instagram.com/explore/", None),
            ("https://www.instagram.com/reels/", None),
            ("https://www.instagram.com/reels/audio/123456789/", None),
            ("https://www.instagram.com/share/", None),
            ("https://www.instagram.com/p/", None),
            ("https://www.instagram.com/p/bad%20code/", None),
            ("https://www.instagram.com/accounts/p/CxAmPlE0001/", None),
            ("https://www.instagram.com/", None),
            ("https://help.instagram.com/p/CxAmPlE0001/", None),
            ("https://instagram.com.example/p/CxAmPlE0001/", None),
            ("https://notinstagram.com/p/CxAmPlE0001/", None),
            ("ftp://instagram.com/p/CxAmPlE0001/", None),
        ] {
            assert_eq!(classify(&url(link)), want, "{link}");
        }
    }

    #[test]
    fn stories_and_highlights_are_recognised() {
        for link in [
            "https://www.instagram.com/stories/some.user_1/",
            "https://www.instagram.com/stories/some.user_1/3000000000000000001/",
            "https://www.instagram.com/stories/highlights/18000000000000001/",
            "https://www.instagram.com/s/aGlnaGxpZ2h0OjE4MDAwMDAwMDAwMDAwMDAx",
        ] {
            assert_eq!(classify(&url(link)), Some(Link::Story), "{link}");
        }
        assert_eq!(classify(&url("https://www.instagram.com/stories/")), None);
    }

    #[test]
    fn the_page_holds_the_post() {
        let none = PatchSet::new();
        let media = page_media(VIDEO_PAGE, &none).expect("the post");
        assert_eq!(media["code"], "CxAmPlE0001");
        assert_eq!(media["if_not_gated_logged_out"]["media_type"], 2);

        // No block names a post: a page of something else.
        assert_eq!(page_media(PAGE, &none), None);
        assert_eq!(page_media("<html><body>nothing</body></html>", &none), None);
        // The key in running text is not the post.
        let prose = r#"<script type="application/json">{"note":"xig_polaris_media"}</script>"#;
        assert_eq!(page_media(prose, &none), None);
        // A block that is cut off is skipped, not fatal.
        let cut = r#"<script type="application/json">{"xig_polaris_media":{"code":</script>"#;
        assert_eq!(page_media(cut, &none), None);

        // A renamed key is a patch away.
        let renamed = VIDEO_PAGE.replace(MEDIA_KEY, "some_new_media");
        assert_eq!(page_media(&renamed, &none), None);
        let mut patches = PatchSet::new();
        patches.set(ID, "media_key", "some_new_media".into());
        let media = page_media(&renamed, &patches).expect("the post");
        assert_eq!(media["code"], "CxAmPlE0001");
    }

    #[test]
    fn a_video_post() {
        let Extraction::Media(info) = read(VIDEO_PAGE, "CxAmPlE0001").expect("video") else {
            panic!("expected media");
        };
        assert_eq!(info.extractor, "instagram");
        assert_eq!(info.id, "CxAmPlE0001");
        assert_eq!(info.title, "First light over the harbour ⛵");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0001/"
        );
        assert!(
            info.description
                .as_deref()
                .is_some_and(|d| d.ends_with("#morning #harbour"))
        );
        assert_eq!(info.timestamp, Some(1_790_000_000));
        assert_eq!(info.duration_ms, Some(12_345));
        let uploader = info.uploader.as_ref().expect("uploader");
        assert_eq!(uploader.name, "Sample Studio");
        assert_eq!(uploader.id.as_deref(), Some("sample.studio"));
        assert_eq!(
            uploader.url.as_ref().map(Url::as_str),
            Some("https://www.instagram.com/sample.studio/")
        );
        assert_eq!(info.http_headers["Referer"], "https://www.instagram.com/");

        // Every listed cover, and the whole frame is the best of them.
        assert_eq!(info.thumbnails.len(), 3);
        let cover = info.best_thumbnail().expect("cover");
        assert_eq!((cover.width, cover.height), (Some(1080), Some(1350)));
        assert!(cover.url.path().ends_with("/cover-0001.jpg"));

        let [video] = info.formats.as_slice() else {
            panic!("one format: {:?}", info.formats);
        };
        assert_eq!(video.id, "video");
        assert_eq!(video.kind, FormatKind::Muxed);
        assert_eq!(video.protocol, Protocol::Http);
        assert_eq!(video.ext, "mp4");
        assert!(video.url.path().ends_with("/clip-0001.mp4"));
        assert_eq!(video.note, None);
    }

    #[test]
    fn a_video_without_listed_covers_shows_its_display_picture() {
        let mut media = page_media(VIDEO_PAGE, &PatchSet::new()).expect("the post");
        media["if_not_gated_logged_out"]["image_versions2"] = Value::Null;
        let Extraction::Media(info) =
            from_json(&media, "CxAmPlE0001", &PatchSet::new()).expect("video")
        else {
            panic!("expected media");
        };
        let [cover] = info.thumbnails.as_slice() else {
            panic!("one cover: {:?}", info.thumbnails);
        };
        assert!(cover.url.as_str().contains("s640x640"));
        assert_eq!((cover.width, cover.height), (None, None));
    }

    #[test]
    fn the_length_comes_from_the_manifest() {
        let length = |manifest: &str| manifest_duration(&Value::from(manifest));
        // Both ways of writing it were seen on 2026-12-25.
        assert_eq!(
            length(
                r#"<MPD type="static" mediaPresentationDuration="PT0H0M4.967S" maxSegmentDuration="PT0H0M2.967S">"#
            ),
            Some(4_967)
        );
        assert_eq!(
            length(r#"<MPD mediaPresentationDuration="PT31.6983642578125S">"#),
            Some(31_698)
        );
        assert_eq!(length("<MPD>"), None);
        assert_eq!(length(r#"<MPD mediaPresentationDuration="soon">"#), None);
        assert_eq!(length(r#"<MPD mediaPresentationDuration="PT5S"#), None);
        assert_eq!(manifest_duration(&Value::Null), None);
    }

    #[test]
    fn a_reel() {
        let Extraction::Media(info) = read(REEL_PAGE, "CxAmPlE0002").expect("reel") else {
            panic!("expected media");
        };
        assert_eq!(info.id, "CxAmPlE0002");
        // No caption, so the title names the account.
        assert_eq!(info.title, "sample.studio on Instagram");
        assert_eq!(info.description, None);
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.instagram.com/reel/CxAmPlE0002/"
        );
        // The date arrives as text here.
        assert_eq!(info.timestamp, Some(1_790_000_100));
        assert_eq!(info.duration_ms, Some(30_000));
        // An empty full name falls back to the user name.
        assert_eq!(
            info.uploader.as_ref().expect("uploader").name,
            "sample.studio"
        );

        let video = &info.formats[0];
        assert_eq!((video.width, video.height), (Some(1080), Some(1920)));
        assert_eq!(video.kind, FormatKind::Muxed);
        assert_eq!(video.note.as_deref(), Some("no sound"));

        let best = Selector::parse("b")
            .expect("selector")
            .select(&info.formats, info.duration_ms);
        assert!(matches!(best, Some(Selection::Single(f)) if f.id == "video"));
    }

    #[test]
    fn a_post_without_its_data_asks_for_an_update() {
        // The key the post sits under was renamed.
        let media = serde_json::json!({ "code": "CxAmPlE0001", "some_new_key": {} });
        let err = from_json(&media, "CxAmPlE0001", &PatchSet::new()).expect_err("unknown");
        assert!(err.to_string().contains("may need an update"), "{err}");
        let mut patches = PatchSet::new();
        patches.set(ID, "shown_key", "some_new_key".into());
        // Found again with a patch: a post with nothing to fetch in it.
        let err = from_json(&media, "CxAmPlE0001", &patches).expect_err("empty");
        assert!(matches!(err, ExtractError::NoMedia(_)), "{err}");
    }

    #[test]
    fn a_video_post_from_the_query() {
        let Extraction::Media(info) = parse(VIDEO, "CxAmPlE0001").expect("video") else {
            panic!("expected media");
        };
        assert_eq!(info.extractor, "instagram");
        assert_eq!(info.id, "CxAmPlE0001");
        assert_eq!(info.title, "First light over the harbour ⛵");
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0001/"
        );
        assert!(
            info.description
                .as_deref()
                .is_some_and(|d| d.ends_with("#morning #harbour"))
        );
        assert_eq!(info.timestamp, Some(1_790_000_000));
        assert_eq!(info.duration_ms, Some(12_345));
        let uploader = info.uploader.as_ref().expect("uploader");
        assert_eq!(uploader.name, "Sample Studio");
        assert_eq!(uploader.id.as_deref(), Some("sample.studio"));
        assert_eq!(
            uploader.url.as_ref().map(Url::as_str),
            Some("https://www.instagram.com/sample.studio/")
        );
        assert_eq!(info.thumbnails.len(), 1);
        assert!(info.thumbnails[0].url.path().ends_with("/cover-0001.jpg"));
        assert_eq!(info.http_headers["Referer"], "https://www.instagram.com/");

        let [video] = info.formats.as_slice() else {
            panic!("one format: {:?}", info.formats);
        };
        assert_eq!(video.id, "video");
        assert_eq!(video.kind, FormatKind::Muxed);
        assert_eq!(video.protocol, Protocol::Http);
        assert_eq!(video.ext, "mp4");
        assert_eq!((video.width, video.height), (Some(1080), Some(1350)));
        assert!(video.url.path().ends_with("/clip-0001.mp4"));
        assert_eq!(video.note, None);
    }

    #[test]
    fn a_reel_from_the_query() {
        let Extraction::Media(info) = parse(REEL, "CxAmPlE0002").expect("reel") else {
            panic!("expected media");
        };
        assert_eq!(info.id, "CxAmPlE0002");
        // No caption, so the title names the account.
        assert_eq!(info.title, "sample.studio on Instagram");
        assert_eq!(info.description, None);
        assert_eq!(
            info.webpage_url.as_str(),
            "https://www.instagram.com/reel/CxAmPlE0002/"
        );
        // The date arrives as text here, the length as a whole number.
        assert_eq!(info.timestamp, Some(1_790_000_100));
        assert_eq!(info.duration_ms, Some(30_000));
        // An empty full name falls back to the user name.
        assert_eq!(
            info.uploader.as_ref().expect("uploader").name,
            "sample.studio"
        );

        let video = &info.formats[0];
        assert_eq!((video.width, video.height), (Some(1080), Some(1920)));
        assert_eq!(video.kind, FormatKind::Muxed);
        assert_eq!(video.note.as_deref(), Some("no sound"));

        let best = Selector::parse("b")
            .expect("selector")
            .select(&info.formats, info.duration_ms);
        assert!(matches!(best, Some(Selection::Single(f)) if f.id == "video"));
    }

    #[test]
    fn a_picture_post_is_a_file() {
        let Extraction::File(file) = read(PICTURE_PAGE, "CxAmPlE0003").expect("picture") else {
            panic!("expected a file");
        };
        assert_eq!(file.extractor, "instagram");
        assert_eq!(file.name, "Blue door, yellow wall.jpg");
        // The whole picture, not one of the scaled ones.
        assert!(file.url.path().ends_with("/picture-0003.jpg"));
        assert!(file.url.as_str().contains("stp=dst-jpg_e35_tt6&"));
        assert_eq!(
            file.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0003/"
        );
        assert_eq!(file.http_headers["Referer"], "https://www.instagram.com/");

        // Without candidates the display picture is what there is.
        let mut media = page_media(PICTURE_PAGE, &PatchSet::new()).expect("the post");
        media["if_not_gated_logged_out"]["image_versions2"] = Value::Null;
        let Extraction::File(file) =
            from_json(&media, "CxAmPlE0003", &PatchSet::new()).expect("picture")
        else {
            panic!("expected a file");
        };
        assert!(file.url.as_str().contains("s640x640"));
    }

    #[test]
    fn a_video_without_its_link_is_not_swapped_for_its_cover() {
        let mut media = page_media(VIDEO_PAGE, &PatchSet::new()).expect("the post");
        media["if_not_gated_logged_out"]["video_versions"] = Value::Null;
        let err = from_json(&media, "CxAmPlE0001", &PatchSet::new()).expect_err("no media");
        assert!(matches!(err, ExtractError::NoMedia(_)), "{err}");
    }

    #[test]
    fn a_picture_post_from_the_query() {
        let Extraction::File(file) = parse(PICTURE, "CxAmPlE0003").expect("picture") else {
            panic!("expected a file");
        };
        assert_eq!(file.extractor, "instagram");
        assert_eq!(file.name, "Blue door, yellow wall.jpg");
        assert!(file.url.path().ends_with("/picture-0003.jpg"));
        assert_eq!(
            file.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0003/"
        );
        assert_eq!(file.http_headers["Referer"], "https://www.instagram.com/");
    }

    #[test]
    fn a_video_without_its_link_from_the_query() {
        let mut reply: Value = serde_json::from_str(VIDEO).expect("fixture");
        reply["data"]["xdt_shortcode_media"]["video_url"] = Value::Null;
        let err = from_reply(&reply, "CxAmPlE0001", &PatchSet::new()).expect_err("no media");
        assert!(matches!(err, ExtractError::NoMedia(_)), "{err}");
    }

    #[test]
    fn a_carousel_keeps_the_order_of_the_post() {
        let Extraction::Playlist(list) = read(CAROUSEL_PAGE, "CxAmPlE0004").expect("carousel")
        else {
            panic!("expected a playlist");
        };
        assert_eq!(list.extractor, "instagram");
        assert_eq!(list.id, "CxAmPlE0004");
        assert_eq!(list.title.as_deref(), Some("A weekend at the market"));
        assert_eq!(
            list.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0004/"
        );

        // Picture, video, picture, video.
        let [
            PlaylistEntry::Url { url: first },
            PlaylistEntry::Media(second),
            PlaylistEntry::Url { url: third },
            PlaylistEntry::Media(fourth),
        ] = list.entries.as_slice()
        else {
            panic!("entries: {:?}", list.entries);
        };
        assert!(first.path().ends_with("/slide-0004-1.jpg"));
        assert!(first.as_str().contains("stp=dst-jpg_e35_tt6&"));
        assert!(third.path().ends_with("/slide-0004-3.webp"));

        // A video is numbered by its place in the post, not by the
        // shortcode the site gives the slide.
        assert_eq!(second.id, "CxAmPlE0004-2");
        assert_eq!(second.title, "A weekend at the market (2)");
        assert_eq!(
            second.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0004/?img_index=2"
        );
        assert!(second.formats[0].url.path().ends_with("/slide-0004-2.mp4"));
        assert_eq!(second.duration_ms, Some(8_500));
        assert!(
            second.thumbnails[0]
                .url
                .path()
                .ends_with("/slide-0004-2.jpg")
        );
        // What a slide lacks comes from the post.
        assert_eq!(second.timestamp, Some(1_790_000_300));
        assert_eq!(
            second.uploader.as_ref().and_then(|u| u.id.as_deref()),
            Some("sample.gallery")
        );
        assert!(
            second
                .description
                .as_deref()
                .is_some_and(|d| d.ends_with("#market"))
        );
        assert_eq!(second.http_headers["Referer"], "https://www.instagram.com/");

        assert_eq!(fourth.id, "CxAmPlE0004-4");
        assert_eq!(fourth.formats[0].id, "video");
        assert!(fourth.formats[0].url.path().ends_with("/slide-0004-4.mp4"));
        assert_eq!(fourth.duration_ms, Some(61_200));
    }

    #[test]
    fn a_carousel_with_nothing_to_fetch_has_no_media() {
        let mut media = page_media(CAROUSEL_PAGE, &PatchSet::new()).expect("the post");
        // One video whose link is gone.
        media["if_not_gated_logged_out"]["carousel_media"] =
            serde_json::json!([{ "media_type": 2, "display_uri": "https://media.example/a.jpg" }]);
        let err = from_json(&media, "CxAmPlE0004", &PatchSet::new()).expect_err("no media");
        assert!(matches!(err, ExtractError::NoMedia(_)), "{err}");
    }

    #[test]
    fn a_carousel_from_the_query() {
        let Extraction::Playlist(list) = parse(CAROUSEL, "CxAmPlE0004").expect("carousel") else {
            panic!("expected a playlist");
        };
        assert_eq!(list.extractor, "instagram");
        assert_eq!(list.id, "CxAmPlE0004");
        assert_eq!(list.title.as_deref(), Some("A weekend at the market"));
        assert_eq!(
            list.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0004/"
        );

        // Picture, video, picture, video.
        let [
            PlaylistEntry::Url { url: first },
            PlaylistEntry::Media(second),
            PlaylistEntry::Url { url: third },
            PlaylistEntry::Media(fourth),
        ] = list.entries.as_slice()
        else {
            panic!("entries: {:?}", list.entries);
        };
        assert!(first.path().ends_with("/slide-0004-1.jpg"));
        assert!(third.path().ends_with("/slide-0004-3.webp"));

        // A video is numbered by its place in the post.
        assert_eq!(second.id, "CxAmPlE0004-2");
        assert_eq!(second.title, "A weekend at the market (2)");
        assert_eq!(
            second.webpage_url.as_str(),
            "https://www.instagram.com/p/CxAmPlE0004/?img_index=2"
        );
        assert_eq!(second.duration_ms, Some(8_500));
        assert!(second.formats[0].url.path().ends_with("/slide-0004-2.mp4"));
        assert!(
            second.thumbnails[0]
                .url
                .path()
                .ends_with("/slide-0004-2.jpg")
        );
        // What a slide lacks comes from the post.
        assert_eq!(second.timestamp, Some(1_790_000_300));
        assert_eq!(
            second.uploader.as_ref().and_then(|u| u.id.as_deref()),
            Some("sample.gallery")
        );
        assert_eq!(second.http_headers["Referer"], "https://www.instagram.com/");

        assert_eq!(fourth.id, "CxAmPlE0004-4");
        let wide = &fourth.formats[0];
        assert_eq!(wide.id, "video");
        assert_eq!((wide.width, wide.height), (Some(1280), Some(720)));
        assert_eq!(fourth.duration_ms, Some(61_200));
    }

    #[test]
    fn a_carousel_from_the_query_with_nothing_to_fetch() {
        let mut reply: Value = serde_json::from_str(CAROUSEL).expect("fixture");
        let slides = &mut reply["data"]["xdt_shortcode_media"]["edge_sidecar_to_children"];
        *slides = serde_json::json!({ "edges": [{ "node": { "is_video": true } }] });
        let err = from_reply(&reply, "CxAmPlE0004", &PatchSet::new()).expect_err("no media");
        assert!(matches!(err, ExtractError::NoMedia(_)), "{err}");
    }

    #[test]
    fn a_post_held_back_from_anonymous_visitors_needs_signing_in() {
        let err = read(GATED_PAGE, "CxAmPlE0005").expect_err("held back");
        assert!(matches!(err, ExtractError::LoginRequired), "{err}");
        // The same when the page names no post object at all.
        let err = from_json(&Value::Null, "CxAmPlE0005", &PatchSet::new()).expect_err("null");
        assert!(matches!(err, ExtractError::LoginRequired), "{err}");
    }

    #[test]
    fn the_not_available_view_is_recognised() {
        let none = PatchSet::new();
        assert_eq!(page_media(MISSING_PAGE, &none), None);
        assert!(is_missing_view(MISSING_PAGE, &none));
        // The pages of posts name that view too, in a table of the web
        // app's pages. That is not the view.
        for page in [VIDEO_PAGE, GATED_PAGE] {
            assert!(!is_missing_view(page, &none));
        }
        let listed = r#"{"553648129.polaris.httpErrorPage":20.5,"tracePolicy":"polaris.postPage"}"#;
        assert!(!is_missing_view(listed, &none));

        // A renamed view is a patch away; an empty marker matches nothing.
        let mut patches = PatchSet::new();
        patches.set(
            ID,
            "missing_marker",
            r#""tracePolicy":"polaris.postPage""#.into(),
        );
        assert!(is_missing_view(VIDEO_PAGE, &patches));
        patches.set(ID, "missing_marker", "".into());
        assert!(!is_missing_view(MISSING_PAGE, &patches));
    }

    #[test]
    fn a_post_hidden_by_the_query_needs_signing_in() {
        let err = parse(HIDDEN, "CxAmPlE0005").expect_err("hidden");
        assert!(matches!(err, ExtractError::LoginRequired), "{err}");
    }

    #[test]
    fn a_missing_post_is_not_found() {
        let err = parse(MISSING, "CxAmPlE0006").expect_err("missing");
        assert!(matches!(err, ExtractError::NotFound), "{err}");
    }

    #[test]
    fn refusals_by_kind() {
        let kind = |json: &str| {
            let reply: Value = serde_json::from_str(json).expect("json");
            from_reply(&reply, "CxAmPlE0001", &PatchSet::new()).expect_err("refused")
        };
        // The answer seen on 2026-12-25. Waiting wins over "require_login".
        let wait = kind(
            r#"{"message":"Please wait a few minutes before you try again.",
                "require_login":true,"igweb_rollout":true,"status":"fail"}"#,
        );
        assert!(matches!(wait, ExtractError::RateLimited), "{wait}");

        let login = kind(r#"{"message":"","require_login":true,"status":"fail"}"#);
        assert!(matches!(login, ExtractError::LoginRequired), "{login}");
        let login = kind(r#"{"message":"Please log in to continue.","status":"fail"}"#);
        assert!(matches!(login, ExtractError::LoginRequired), "{login}");

        let country = kind(r#"{"message":"Not available in your country.","status":"fail"}"#);
        assert!(matches!(country, ExtractError::GeoBlocked), "{country}");

        let other = kind(r#"{"message":"Something else happened.","status":"fail"}"#);
        assert_eq!(
            other.to_string(),
            "the site refused: Something else happened"
        );
        let silent = kind(r#"{"status":"fail"}"#);
        assert!(matches!(silent, ExtractError::Refused(_)), "{silent}");
    }

    #[test]
    fn an_unknown_answer_asks_for_an_update() {
        let kind = |json: &str| {
            let reply: Value = serde_json::from_str(json).expect("json");
            from_reply(&reply, "CxAmPlE0001", &PatchSet::new()).expect_err("unknown")
        };
        // The query itself was turned down, for instance a retired document.
        let failed = kind(r#"{"data":null,"errors":[{"message":"Unknown document"}]}"#);
        assert!(matches!(failed, ExtractError::Parse { .. }), "{failed}");
        assert!(failed.to_string().contains("Unknown document"), "{failed}");

        let renamed = kind(r#"{"data":{"some_new_key":{}},"status":"ok"}"#);
        assert!(
            renamed.to_string().contains("may need an update"),
            "{renamed}"
        );
    }

    #[test]
    fn a_renamed_key_or_phrase_is_fixed_with_a_patch() {
        let renamed = VIDEO.replace(QUERY_MEDIA_KEY, "some_new_key");
        let reply: Value = serde_json::from_str(&renamed).expect("json");
        assert!(from_reply(&reply, "CxAmPlE0001", &PatchSet::new()).is_err());
        let mut patches = PatchSet::new();
        patches.set(ID, "query_media_key", "some_new_key".into());
        assert!(from_reply(&reply, "CxAmPlE0001", &patches).is_ok());

        let reply = serde_json::json!({ "message": "Slow down for now", "status": "fail" });
        patches.set(ID, "wait_phrase", "slow down".into());
        let err = from_reply(&reply, "CxAmPlE0001", &patches).expect_err("refused");
        assert!(matches!(err, ExtractError::RateLimited), "{err}");
    }

    #[test]
    fn the_post_page_hands_out_its_keys() {
        let keys = page_keys(PAGE, &PatchSet::new());
        assert_eq!(keys.token.as_deref(), Some("AdExampleTokenExample00001"));
        assert_eq!(keys.csrf.as_deref(), Some("ExampleCsrfValue000001"));
        assert_eq!(keys.app_id.as_deref(), Some("100000000000001"));

        // A page without them is not an error here: the query is still
        // sent, and its answer decides.
        let bare = page_keys("<html><body>nothing</body></html>", &PatchSet::new());
        assert_eq!(bare, PageKeys::default());
        // Values that are cut off or not plain are not trusted.
        assert_eq!(quoted_after(r#""csrf_token":"abc"#, CSRF_MARKER), None);
        assert_eq!(quoted_after(r#""csrf_token":"a b""#, CSRF_MARKER), None);
        assert_eq!(quoted_after(r#""csrf_token":"""#, CSRF_MARKER), None);

        // Moved values are found again with a patch.
        let moved = PAGE.replace(r#""LSD",[],{"token":""#, r#""NewToken",[],{"value":""#);
        assert_eq!(page_keys(&moved, &PatchSet::new()).token, None);
        let mut patches = PatchSet::new();
        patches.set(ID, "token_marker", r#""NewToken",[],{"value":""#.into());
        assert_eq!(
            page_keys(&moved, &patches).token.as_deref(),
            Some("AdExampleTokenExample00001")
        );
    }

    #[test]
    fn the_query_is_sent_as_a_form() {
        let form = query_form("Cx-_mPlE002", Some("Ad+Token/1"), &PatchSet::new());
        let sent: Vec<(String, String)> = url(&format!("https://form.example/?{form}"))
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let field = |name: &str| {
            sent.iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(field("lsd"), Some("Ad+Token/1"));
        assert_eq!(field("doc_id"), Some(DOC_ID));
        assert_eq!(field("fb_api_req_friendly_name"), Some(QUERY_NAME));
        let variables: Value =
            serde_json::from_str(field("variables").expect("variables")).expect("json");
        assert_eq!(variables["shortcode"], "Cx-_mPlE002");
        assert!(variables["hoisted_comment_id"].is_null());
        // Nothing is left for the server to misread.
        assert!(!form.contains(['{', '"', ' ', '+']), "{form}");

        // Without a token the field is left out, not sent empty.
        assert!(!query_form("CxAmPlE0001", None, &PatchSet::new()).contains("lsd="));

        // A new query is a patch away.
        let mut patches = PatchSet::new();
        patches.set(ID, "doc_id", "123".into());
        patches.set(ID, "variables", r#"{"code":"{shortcode}"}"#.into());
        let form = query_form("CxAmPlE0001", None, &patches);
        assert!(form.contains("doc_id=123"), "{form}");
        assert!(
            form.contains("variables=%7B%22code%22%3A%22CxAmPlE0001%22%7D"),
            "{form}"
        );
    }

    #[test]
    fn the_answer_is_read_as_json() {
        assert_eq!(
            read_reply(r#" {"status":"ok"}"#).expect("json")["status"],
            "ok"
        );
        assert_eq!(
            read_reply(r#"for (;;);{"status":"ok"}"#).expect("guarded")["status"],
            "ok"
        );
        // Seen on 2026-12-25: a query the site did not run came back as a page.
        let page = read_reply("<!DOCTYPE html><html></html>").expect_err("page");
        assert!(page.to_string().contains("web page"), "{page}");
        assert!(matches!(
            read_reply("not json"),
            Err(ExtractError::Parse { .. })
        ));
    }

    #[test]
    fn failed_requests_by_status() {
        use allmedia_net::{NetError, StatusCode};
        let failed = |status: u16, step: Step| {
            let net = NetError::Status {
                status: StatusCode::from_u16(status).expect("status"),
                url: url("https://www.instagram.com/graphql/query"),
            };
            by_status(ExtractError::Net(net), step)
        };
        assert!(matches!(failed(404, Step::Page), ExtractError::NotFound));
        // The query's address answering 404 says nothing about the post.
        assert!(matches!(
            failed(404, Step::Query),
            ExtractError::Parse { .. }
        ));
        for step in [Step::Page, Step::Query] {
            assert!(matches!(failed(401, step), ExtractError::RateLimited));
            assert!(matches!(failed(429, step), ExtractError::RateLimited));
            assert!(matches!(failed(403, step), ExtractError::Refused(_)));
            // Anything else stays what it was.
            assert_eq!(failed(500, step).http_status(), Some(500));
        }
        assert!(matches!(
            by_status(ExtractError::Drm, Step::Page),
            ExtractError::Drm
        ));
    }

    #[test]
    fn the_sign_in_page_is_recognised() {
        assert!(is_login_page(&url(
            "https://www.instagram.com/accounts/login/?next=%2Fp%2FCxAmPlE0001%2F"
        )));
        assert!(!is_login_page(&url(
            "https://www.instagram.com/p/CxAmPlE0001/"
        )));
    }

    #[test]
    fn requests_go_to_the_patched_base() {
        let none = PatchSet::new();
        assert_eq!(
            api_url(&none, QUERY_PATH).expect("url").as_str(),
            "https://www.instagram.com/graphql/query"
        );
        let mut patches = PatchSet::new();
        patches.set(ID, "api_base", "http://127.0.0.1:8080/".into());
        assert_eq!(
            api_url(&patches, "/p/CxAmPlE0001/").expect("url").as_str(),
            "http://127.0.0.1:8080/p/CxAmPlE0001/"
        );
        patches.set(ID, "api_base", "not a link".into());
        assert!(matches!(
            api_url(&patches, "/p/CxAmPlE0001/"),
            Err(ExtractError::Parse { .. })
        ));
    }
}
