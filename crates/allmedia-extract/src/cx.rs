use std::{collections::HashMap, sync::Arc, time::Duration};

use allmedia_net::{Method, Net, NetResponse, RequestBuilder};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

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

/// What an extractor gets to work with: the shared HTTP client and the patch
/// set. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ExtractCx {
    net: Net,
    patches: Arc<PatchSet>,
    page_limit: usize,
}

impl ExtractCx {
    pub fn new(net: Net) -> Self {
        Self {
            net,
            patches: Arc::new(PatchSet::new()),
            page_limit: DEFAULT_PAGE_LIMIT,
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
        let request = with_headers(self.net.get(url.clone()), headers);
        Ok(self.net.send_builder(request).await?)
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
        let request = with_headers(self.net.get(url.clone()), headers);
        Ok(self.net.send_builder_any(request).await?)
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
        let request = with_headers(request, headers);
        Ok(self.net.send_builder(request).await?)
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
        let request = with_headers(request, headers);
        Ok(self.net.send_builder_any(request).await?)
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
        let (_, text) = self.read_text(response).await?;
        serde_json::from_str(&text).map_err(|e| ExtractError::parse(extractor, e.to_string()))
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
        let (_, text) = self.get_text(url, headers).await?;
        serde_json::from_str(&text).map_err(|e| ExtractError::parse(extractor, e.to_string()))
    }

    /// Reads a response body as UTF-8 (lossy), up to the page limit.
    pub async fn read_text(
        &self,
        mut response: NetResponse,
    ) -> Result<(Url, String), ExtractError> {
        let url = response.url().clone();
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            let room = self.page_limit.saturating_sub(body.len());
            body.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if body.len() >= self.page_limit {
                break;
            }
        }
        Ok((url, String::from_utf8_lossy(&body).into_owned()))
    }

    /// Reads the body of a refused reply, where a site may say why. Never
    /// fails: the status and the link already say what happened, so of a body
    /// that breaks off or stalls this is what came, perhaps nothing.
    pub async fn read_refusal(&self, response: NetResponse) -> String {
        response.text_within(REFUSAL_WAIT, self.page_limit).await
    }
}

fn with_headers(mut request: RequestBuilder, headers: &[(&str, &str)]) -> RequestBuilder {
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request
}

#[cfg(test)]
mod tests {
    use super::PatchSet;

    #[test]
    fn patch_lookup_with_defaults() {
        let p = PatchSet::from_json(r#"{"site": {"doc_id": "123", "n": 5}}"#).expect("json");
        assert_eq!(p.str("site", "doc_id", "000"), "123");
        assert_eq!(p.str("site", "missing", "000"), "000");
        assert_eq!(p.str("site", "n", "000"), "000"); // not a string
        assert_eq!(p.str("other", "doc_id", "000"), "000");
    }
}
