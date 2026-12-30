use std::{collections::HashMap, fmt, sync::Arc, time::Duration};

use allmedia_net::{
    HopHeaders, Method, Net, NetError, NetResponse, RequestBuilder, SendOptions, decode_text,
    header::{CONTENT_TYPE, HeaderValue},
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::{Origin, Url};

use crate::ExtractError;

/// Largest page or API response an extractor reads (pages above this are
/// almost certainly not something we want to parse).
pub const DEFAULT_PAGE_LIMIT: usize = 8 * 1024 * 1024;

/// Longest wait for the body of a refusal. It is short and follows its
/// headers at once, or is not worth waiting for.
const REFUSAL_WAIT: Duration = Duration::from_secs(5);

/// Site constants that change over time, keyed by extractor id, then name.
///
/// Extractors read volatile values through here with a compiled-in default,
/// so a newer value can be supplied without rebuilding. Fetching and
/// verifying patch files is a separate concern; this is only the lookup.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PatchSet {
    values: HashMap<String, HashMap<String, Value>>,
}

impl PatchSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses `{"<extractor>": {"<name>": <value>, ...}, ...}`.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        Ok(Self {
            values: serde_json::from_str(json)?,
        })
    }

    pub fn set(&mut self, extractor: &str, name: &str, value: Value) {
        self.values
            .entry(extractor.to_owned())
            .or_default()
            .insert(name.to_owned(), value);
    }

    pub fn get(&self, extractor: &str, name: &str) -> Option<&Value> {
        self.values.get(extractor)?.get(name)
    }

    /// A string value, or `default` if it's missing or not a string.
    pub fn str<'a>(&'a self, extractor: &str, name: &str, default: &'a str) -> &'a str {
        self.get(extractor, name)
            .and_then(Value::as_str)
            .unwrap_or(default)
    }
}

/// Request headers that only mean something for the one request they were
/// written for: those of its connection, its body, the part of the file it
/// wanted and the copy its sender had already.
const NOT_FORWARDED: &[&str] = &[
    "accept-encoding",
    "connection",
    "content-length",
    "expect",
    "host",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "if-unmodified-since",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "range",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// What an extractor gets to work with: the shared HTTP client, the patch
/// set and the headers that came with the user's link. Cheap to clone.
///
/// `Debug` names those headers and leaves out their values: they can be the
/// user's cookies.
#[derive(Debug, Clone)]
pub struct ExtractCx {
    net: Net,
    patches: Arc<PatchSet>,
    page_limit: usize,
    link: Option<Arc<LinkHeaders>>,
    each_hop: HopHeaders,
}

/// The headers that came with a link, and the only origin they are for.
struct LinkHeaders {
    origin: Origin,
    headers: Vec<(String, String)>,
}

impl fmt::Debug for LinkHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("LinkHeaders")
            .field("origin", &self.origin.ascii_serialization())
            .field("names", &names)
            .finish_non_exhaustive()
    }
}

impl ExtractCx {
    pub fn new(net: Net) -> Self {
        Self {
            net,
            patches: Arc::new(PatchSet::new()),
            page_limit: DEFAULT_PAGE_LIMIT,
            link: None,
            each_hop: HopHeaders::default(),
        }
    }

    pub fn with_patches(mut self, patches: Arc<PatchSet>) -> Self {
        self.patches = patches;
        self
    }

    pub fn with_page_limit(mut self, bytes: usize) -> Self {
        self.page_limit = bytes;
        self
    }

    /// A context for one link that came with headers of its own, such as the
    /// `Cookie` and `Referer` a browser had for it. They replace those of an
    /// earlier call.
    ///
    /// Every request made through the context to the origin of `link` (its
    /// scheme, host and port) carries them. A header the request sets itself
    /// wins, whatever its case. Requests to any other origin carry none of
    /// them, and neither do requests made with [`ExtractCx::net`] directly.
    /// Headers that [`ExtractCx::forwards`] refuses are dropped.
    ///
    /// When a redirect takes such a request to another origin, they are all
    /// left behind, and a redirect back does not bring them again. Of the
    /// headers the request sets itself, `Referer` and those that
    /// [`is_credential`](allmedia_net::is_credential) recognises stay behind.
    pub fn with_link_headers(&self, link: &Url, headers: &[(String, String)]) -> ExtractCx {
        let headers: Vec<_> = headers
            .iter()
            .filter(|(name, _)| Self::forwards(name))
            .cloned()
            .collect();
        let link = (!headers.is_empty()).then(|| {
            Arc::new(LinkHeaders {
                origin: link.origin(),
                headers,
            })
        });
        Self {
            link,
            ..self.clone()
        }
    }

    /// A context whose requests ask `headers` for more of them, each at the
    /// link it goes to and again at every link a redirect leads to: for the
    /// cookies that the user handed over for a site. They replace those of an
    /// earlier call.
    ///
    /// A request made with [`ExtractCx::net`] directly has to ask for itself:
    /// see [`ExtractCx::hop_headers`].
    pub fn with_hop_headers(mut self, headers: HopHeaders) -> Self {
        self.each_hop = headers;
        self
    }

    /// What [`ExtractCx::with_hop_headers`] set, for a request that is made
    /// with [`ExtractCx::net`] directly.
    pub fn hop_headers(&self) -> &HopHeaders {
        &self.each_hop
    }

    /// Whether a header that came with a link may be sent again with other
    /// requests. `false` for the ones that belong to a single request or its
    /// connection: `Host`, `Content-Length`, `Range`, `Accept-Encoding`, the
    /// conditions (`If-None-Match`), the hop-by-hop headers of HTTP and the
    /// `:authority` kind of HTTP/2.
    pub fn forwards(name: &str) -> bool {
        let name = name.trim();
        !name.starts_with(':') && !NOT_FORWARDED.iter().any(|n| name.eq_ignore_ascii_case(n))
    }

    pub fn net(&self) -> &Net {
        &self.net
    }

    pub fn patches(&self) -> &PatchSet {
        &self.patches
    }

    /// Sends a GET with extra headers. The caller reads the body.
    pub async fn get(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Result<NetResponse, ExtractError> {
        let request = self.with_headers(self.net.get(url.clone()), url, headers);
        Ok(send(&self.net, request).await?)
    }

    /// Like [`ExtractCx::get`], but returns the reply whatever its status, for
    /// sites that say why they refuse in the headers or the body. Check
    /// `status()` before trusting the reply. [`ExtractCx::read_text`] reads it,
    /// or [`ExtractCx::read_refusal`] if it is one. An `Err` means there was no
    /// reply at all.
    pub async fn get_any(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Result<NetResponse, ExtractError> {
        let request = self.with_headers(self.net.get(url.clone()), url, headers);
        Ok(send_any(&self.net, request).await?)
    }

    /// Asks for the headers of a file and not for the file. For a server that
    /// makes the file first when it is asked for even one byte of it; others
    /// tell more in the reply to a GET for a range.
    pub async fn head(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Result<NetResponse, ExtractError> {
        let request = self.net.request(Method::HEAD, url.clone());
        let request = self.with_headers(request, url, headers);
        Ok(send(&self.net, request).await?)
    }

    /// Sends a POST with extra headers and a body. The caller reads the
    /// reply. Name the body's type in `headers` (`Content-Type`:
    /// `application/json`, or `application/x-www-form-urlencoded` for a form).
    pub async fn post(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
        body: impl Into<String>,
    ) -> Result<NetResponse, ExtractError> {
        let request = self
            .net
            .request(Method::POST, url.clone())
            .body(body.into());
        let request = self.with_headers(request, url, headers);
        Ok(send(&self.net, request).await?)
    }

    /// Like [`ExtractCx::post`], but returns the reply whatever its status.
    /// See [`ExtractCx::get_any`].
    pub async fn post_any(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
        body: impl Into<String>,
    ) -> Result<NetResponse, ExtractError> {
        let request = self
            .net
            .request(Method::POST, url.clone())
            .body(body.into());
        let request = self.with_headers(request, url, headers);
        Ok(send_any(&self.net, request).await?)
    }

    /// POSTs `body` as JSON and parses the JSON reply.
    pub async fn post_json<T: DeserializeOwned>(
        &self,
        extractor: &'static str,
        url: &Url,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<T, ExtractError> {
        let mut all = vec![("Content-Type", "application/json")];
        all.extend_from_slice(headers);
        let response = self.post(url, &all, body.to_string()).await?;
        self.read_json(extractor, response).await
    }

    /// Fetches a page as text. Returns the final URL (after redirects) too.
    pub async fn get_text(
        &self,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Result<(Url, String), ExtractError> {
        let response = self.get(url, headers).await?;
        self.read_text(response).await
    }

    /// Fetches and parses JSON.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        extractor: &'static str,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Result<T, ExtractError> {
        let response = self.get(url, headers).await?;
        self.read_json(extractor, response).await
    }

    /// Reads a response body as text, up to the page limit, in the encoding
    /// its header or the page itself names (see [`decode_text`]).
    ///
    /// The limit is on the bytes received. Text in another encoding than
    /// UTF-8 can be longer, up to three times.
    pub async fn read_text(&self, response: NetResponse) -> Result<(Url, String), ExtractError> {
        let url = response.url().clone();
        let content_type = response.headers().get(CONTENT_TYPE).cloned();
        let body = self.read_body(response).await?;
        Ok((url, decode_text(body, content_type.as_ref())))
    }

    /// Reads and parses a JSON reply. That is UTF-8 whatever its header says,
    /// also when it is served as a page.
    async fn read_json<T: DeserializeOwned>(
        &self,
        extractor: &'static str,
        response: NetResponse,
    ) -> Result<T, ExtractError> {
        let body = self.read_body(response).await?;
        let json = HeaderValue::from_static("application/json");
        serde_json::from_str(&decode_text(body, Some(&json)))
            .map_err(|e| ExtractError::parse(extractor, e.to_string()))
    }

    /// The bytes of a response body, up to the page limit.
    async fn read_body(&self, mut response: NetResponse) -> Result<Vec<u8>, ExtractError> {
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            let room = self.page_limit.saturating_sub(body.len());
            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if body.len() >= self.page_limit {
                break;
            }
        }
        Ok(body)
    }

    /// Reads the body of a refused reply, where a site may say why. Never
    /// fails: the status and the link already say what happened, so of a body
    /// that breaks off or stalls this is what came, perhaps nothing.
    pub async fn read_refusal(&self, response: NetResponse) -> String {
        response.text_within(REFUSAL_WAIT, self.page_limit).await
    }

    /// Adds a request's own headers, and those of the user's link if the
    /// request goes to its origin. The options keep them there.
    fn with_headers(
        &self,
        mut request: RequestBuilder,
        url: &Url,
        headers: &[(&str, &str)],
    ) -> Prepared {
        let mut options = SendOptions::new().each_hop(&self.each_hop);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let Some(link) = self.link.as_ref().filter(|l| l.origin == url.origin()) else {
            return (request, options);
        };
        for (name, value) in &link.headers {
            let name = name.trim();
            if !headers
                .iter()
                .any(|(own, _)| own.eq_ignore_ascii_case(name))
            {
                request = request.header(name, value);
                options = options.for_origin([name]);
            }
        }
        (request, options)
    }
}

/// A request, and how it is to be sent.
type Prepared = (RequestBuilder, SendOptions);

/// See [`Net::send`].
async fn send(net: &Net, (request, options): Prepared) -> Result<NetResponse, NetError> {
    net.send_with(request.build()?, &options).await
}

/// See [`Net::send_any`].
async fn send_any(net: &Net, (request, options): Prepared) -> Result<NetResponse, NetError> {
    net.send_any_with(request.build()?, &options).await
}

#[cfg(test)]
mod tests {
    use allmedia_net::{Net, NetConfig};
    use url::Url;

    use super::{ExtractCx, PatchSet};

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    /// The headers of a GET for `to` that sets `own`, from a context for
    /// `https://site.example/watch` and `given`.
    fn sent(given: &[(&str, &str)], own: &[(&str, &str)], to: &str) -> Vec<(String, String)> {
        let given: Vec<_> = given
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
            .with_link_headers(&url("https://site.example/watch"), &given);
        let to = url(to);
        let request = cx
            .with_headers(cx.net.get(to.clone()), &to, own)
            .0
            .build()
            .expect("request");
        request
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().expect("text").to_owned()))
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn link_headers_go_to_the_links_origin_only() {
        let given = [("Cookie", "sid=1"), ("Referer", "https://site.example/")];
        let all = pairs(&[("cookie", "sid=1"), ("referer", "https://site.example/")]);
        for same in [
            "https://site.example/api?x=1",
            "https://site.example:443/",
            "https://SITE.example/a",
        ] {
            assert_eq!(sent(&given, &[], same), all, "{same}");
        }
        for other in [
            "http://site.example/watch",
            "https://site.example:8443/watch",
            "https://cdn.site.example/watch",
            "https://other.example/watch",
        ] {
            assert_eq!(sent(&given, &[], other), pairs(&[]), "{other}");
        }
    }

    #[test]
    fn a_requests_own_header_wins() {
        let given = [("COOKIE", "sid=1"), ("User-Agent", "Browser/1")];
        assert_eq!(
            sent(&given, &[("cookie", "own=2")], "https://site.example/api"),
            pairs(&[("cookie", "own=2"), ("user-agent", "Browser/1")])
        );
    }

    #[test]
    fn headers_of_a_single_request_are_dropped() {
        let given = [
            ("Host", "evil.example"),
            ("Content-Length", "5"),
            ("connection", "keep-alive"),
            ("Range", "bytes=0-1"),
            ("Accept-Encoding", "br"),
            ("Transfer-Encoding", "chunked"),
            (" TE ", "trailers"),
            ("Upgrade", "h2c"),
            ("If-None-Match", "\"v1\""),
            (":authority", "site.example"),
            ("X-Kept", "1"),
        ];
        assert_eq!(
            sent(&given, &[], "https://site.example/"),
            pairs(&[("x-kept", "1")])
        );
    }

    #[test]
    fn debug_names_the_link_headers_and_hides_their_values() {
        let cx = ExtractCx::new(Net::new(&NetConfig::default()).expect("net")).with_link_headers(
            &url("https://user:hunter2@site.example/watch?sig=s1g"),
            &pairs(&[("Cookie", "sid=t0psecret"), ("X-Key", "k3y")]),
        );
        let printed = format!("{cx:?} {cx:#?}");
        for secret in ["t0psecret", "k3y", "hunter2", "s1g"] {
            assert!(!printed.contains(secret), "{printed}");
        }
        assert!(printed.contains("Cookie"), "{printed}");
    }

    #[test]
    fn patch_lookup_with_defaults() {
        let p = PatchSet::from_json(r#"{"site": {"doc_id": "123", "n": 5}}"#).expect("json");
        assert_eq!(p.str("site", "doc_id", "000"), "123");
        assert_eq!(p.str("site", "missing", "000"), "000");
        assert_eq!(p.str("site", "n", "000"), "000"); // not a string
        assert_eq!(p.str("other", "doc_id", "000"), "000");
    }
}
