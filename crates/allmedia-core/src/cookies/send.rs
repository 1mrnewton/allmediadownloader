//! Which cookies go with a request.
//!
//! The jar is asked at every link a request goes to, also at each one that a
//! redirect leads to, and answers for that one link. So what is for one site
//! never gets to another, whoever sends the request: the extractors, the
//! engine, or what fetches the pieces of a stream.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};

use allmedia_cookies::{Cookie, CookieJar};
use allmedia_engine::SourceRequest;
use allmedia_extract::ExtractError;
use allmedia_net::{
    HopHeaders,
    header::{COOKIE, HeaderMap, HeaderValue},
};

use super::Cookies;
use crate::{Failure, FailureKind, failure::server_of};

/// The servers that got cookies of the jar in one run of a job, or in one look
/// at a link. Clones are the same.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sent(Arc<Mutex<HashSet<Box<str>>>>);

impl Cookies {
    /// `link` with the cookies there are now, for every request of the work
    /// that begins with it. They are handed on with it: to the page, to what is
    /// found there, and to the links that are found when those have expired.
    pub(crate) fn with(&self, link: SourceRequest) -> (SourceRequest, Sent) {
        let sent = Sent::default();
        let jar = self.now();
        if jar.is_empty() {
            // Nobody is asked, and the requests are as they always were.
            return (link, sent);
        }
        let brings_own = (link.headers.iter())
            .any(|(name, _)| name.trim().eq_ignore_ascii_case(COOKIE.as_str()));
        let own = brings_own.then(|| link.url.origin());
        let noted = sent.clone();
        let hop = HopHeaders::new(move |url, headers| {
            let is_own = own.as_ref().is_some_and(|own| *own == url.origin());
            if is_own && headers.contains_key(COOKIE) {
                // What came with the link is what a browser would send right
                // now, all of it.
                return HeaderMap::new();
            }
            let Some(value) = header(&jar, url, headers) else {
                return HeaderMap::new();
            };
            lock(&noted.0).insert(server_of(url));
            HeaderMap::from_iter([(COOKIE, value)])
        });
        (link.each_hop(hop), sent)
    }
}

/// The server that a look at a page asked last, once it has asked one. That a
/// login is needed, an extractor says without a word about who wants it: it
/// is what it has read last.
#[derive(Debug, Default)]
pub(crate) struct Asked(Arc<Mutex<Option<Box<str>>>>);

impl Asked {
    /// `link` for a look that is watched. Not if no cookies go with it: then
    /// there is nothing to tell, and its requests are left alone.
    pub(crate) fn by(&self, link: &SourceRequest) -> SourceRequest {
        let mut link = link.clone();
        if !link.each_hop.is_none() {
            let last = self.0.clone();
            link.each_hop = link.each_hop.then(&HopHeaders::new(move |url, _| {
                *lock(&last) = Some(server_of(url));
                HeaderMap::new()
            }));
        }
        link
    }

    /// The failure of that look.
    pub(crate) fn failed(self, error: ExtractError) -> Failure {
        let mut failure = Failure::from(error);
        if failure.kind == FailureKind::SignInNeeded {
            failure.facts.refused_by = lock(&self.0).take();
        }
        failure
    }
}

/// Nothing that runs under these locks can leave a half behind.
fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `Cookie` header for `url`, with those cookies that are in `headers`
/// already: an extractor's own, which win over saved ones of the same name.
/// `None` if the jar has nothing to add.
fn header(jar: &CookieJar, url: &allmedia_net::Url, headers: &HeaderMap) -> Option<HeaderValue> {
    let there: Vec<&[u8]> = (headers.get_all(COOKIE).iter())
        .map(HeaderValue::as_bytes)
        .collect();
    let is_there = |cookie: &Cookie| {
        let mut pairs = there.iter().flat_map(|all| all.split(|byte| *byte == b';'));
        pairs.any(|pair| {
            let name = pair.split(|byte| *byte == b'=').next();
            name.is_some_and(|name| name.trim_ascii() == cookie.name().as_bytes())
        })
    };
    let mut saved = jar.cookies_for(url, SystemTime::now());
    saved.retain(|cookie| !is_there(cookie));
    if saved.is_empty() {
        return None;
    }
    let mut all: Vec<Vec<u8>> = there.iter().map(|value| value.to_vec()).collect();
    all.extend(
        (saved.iter()).map(|cookie| format!("{}={}", cookie.name(), cookie.value()).into_bytes()),
    );
    let mut value = HeaderValue::from_bytes(&all.join(&b"; "[..])).ok()?;
    value.set_sensitive(true);
    Some(value)
}

impl Sent {
    /// Adds to a failure that asks for a login whether the server that asks
    /// had got saved cookies. Then they are of no use any more, or their user
    /// may not see this either. Those that another server got say nothing
    /// about that.
    pub(crate) fn note(&self, failure: &mut Failure) {
        if let Some(server) = failure.facts.refused_by.take() {
            failure.facts.cookies_sent = lock(&self.0).contains(&server);
        }
    }

    /// The same for what a look comes to.
    pub(crate) async fn noted<T>(
        self,
        look: impl Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        let mut looked = look.await;
        if let Err(failure) = &mut looked {
            self.note(failure);
        }
        looked
    }
}

#[cfg(test)]
mod tests {
    use allmedia_cookies::CookieList;
    use allmedia_net::{Method, Request, Url};

    use super::*;
    use crate::{CoreConfig, cookies::CookiesError, media::link_request};

    /// Cookies of one site, from lines without the numbers nobody needs here:
    /// host, whether it is secure, name and value.
    fn saved(lines: &[(&str, &str, &str, &str)]) -> Cookies {
        let cookies = Cookies::load(&CoreConfig::new(""));
        import(&cookies, lines);
        cookies
    }

    fn import(cookies: &Cookies, lines: &[(&str, &str, &str, &str)]) {
        let mut text = String::new();
        for (host, secure, name, value) in lines {
            text += &format!("{host}\tFALSE\t/\t{secure}\t0\t{name}\t{value}\n");
        }
        let list = CookieList::from_cookies_txt(text.as_bytes()).unwrap();
        let now = SystemTime::now();
        let imported: Result<_, CookiesError> =
            cookies.change(|jar| jar.import(list, lines[0].0, now));
        imported.unwrap();
    }

    /// What a request to `url` with these cookies of its own sends, in work
    /// that began with `link`.
    fn sent(link: &SourceRequest, url: &str, own: &[&str]) -> Vec<String> {
        let mut request = Request::new(Method::GET, Url::parse(url).unwrap());
        for own in own {
            let own = HeaderValue::from_str(own).unwrap();
            request.headers_mut().append(COOKIE, own);
        }
        link.each_hop.add_to(&mut request);
        let cookies = request.headers().get_all(COOKIE).iter();
        cookies.map(|v| v.to_str().unwrap().to_owned()).collect()
    }

    fn link(headers: &[(&str, &str)]) -> SourceRequest {
        let own = headers.iter().map(|(n, v)| (n.to_string(), v.to_string()));
        let url = Url::parse("https://example.com/watch").unwrap();
        link_request(url, &own.collect::<Vec<_>>())
    }

    #[test]
    fn they_join_those_of_an_extractor_in_one_header() {
        let cookies = saved(&[
            ("example.com", "TRUE", "sid", "saved"),
            ("example.com", "FALSE", "lang", "en"),
        ]);
        let (link, noted) = cookies.with(link(&[]));
        let to = "https://example.com/clip.mp4";
        for shown in [format!("{cookies:?}"), format!("{link:?} {noted:?}")] {
            assert!(!shown.contains("saved"), "{shown}");
        }
        assert_eq!(sent(&link, "https://elsewhere.example/", &["a=1"]), ["a=1"]);
        assert!(lock(&noted.0).is_empty());
        assert_eq!(sent(&link, to, &[]), ["sid=saved; lang=en"]);
        assert!(lock(&noted.0).contains("https://example.com"));
        assert_eq!(
            sent(&link, to, &["sid=fresh; a=1"]),
            ["sid=fresh; a=1; lang=en"]
        );
        assert_eq!(
            sent(&link, to, &["a=1", "lang =gh"]),
            ["a=1; lang =gh; sid=saved"]
        );
        // Both are there: nothing is changed.
        assert_eq!(sent(&link, to, &["lang=gh; sid=1"]), ["lang=gh; sid=1"]);
        // On an open way there is only what may go it.
        assert_eq!(sent(&link, "http://example.com/", &[]), ["lang=en"]);
    }

    #[test]
    fn those_that_came_with_the_link_are_all_there_is_for_its_server() {
        let cookies = saved(&[("example.com", "FALSE", "sid", "saved")]);
        let (link, _) = cookies.with(link(&[("cOOkie", "a=1")]));
        assert_eq!(sent(&link, "https://example.com/x", &["a=1"]), ["a=1"]);
        // Its own were left behind on the way here.
        assert_eq!(sent(&link, "http://example.com/x", &[]), ["sid=saved"]);
    }

    #[test]
    fn a_change_is_for_what_begins_afterwards() {
        let cookies = saved(&[("example.com", "FALSE", "sid", "old")]);
        let (before, _) = cookies.with(link(&[]));
        import(&cookies, &[("example.com", "FALSE", "sid", "new")]);
        let (after, _) = cookies.with(link(&[]));
        let to = "https://example.com/";
        assert_eq!(sent(&before, to, &[]), ["sid=old"]);
        assert_eq!(sent(&after, to, &[]), ["sid=new"]);
        cookies
            .change(|jar| Ok(jar.remove_site("example.com")))
            .unwrap();
        assert!(cookies.with(link(&[])).0.each_hop.is_none());
    }
}
