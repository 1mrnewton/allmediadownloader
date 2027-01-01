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

use allmedia_assemble::{AssembleError, PartError};
use allmedia_cookies::{Cookie, CookieJar};
use allmedia_engine::{EngineError, SourceRequest};
use allmedia_extract::ExtractError;
use allmedia_net::{
    HopHeaders, NetError, Url,
    header::{COOKIE, HeaderMap, HeaderValue},
};
use allmedia_stream::StreamError;

use super::Cookies;
use crate::{Failure, FailureKind};

/// Which servers were asked in one run of a job, or in one look at a page, and
/// which of them got cookies of the jar. Clones are the same.
#[derive(Debug, Clone, Default)]
pub(crate) struct Sent {
    asked: Arc<Mutex<Asked>>,
    /// The jar they are from. `None` for a look of its own.
    jar: Option<Arc<CookieJar>>,
}

#[derive(Debug, Default)]
struct Asked {
    /// Those that got some, as [`server_of`] names them.
    got_some: HashSet<Box<str>>,
    last: Option<Box<str>>,
}

/// An error of a download, or of what is read for one. If a server's answer is
/// behind it, it knows the link that was answered.
pub(crate) trait OfServer {
    fn net(&self) -> Option<&NetError>;
}

impl OfServer for EngineError {
    fn net(&self) -> Option<&NetError> {
        match self {
            Self::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl OfServer for AssembleError {
    fn net(&self) -> Option<&NetError> {
        let Self::Part { cause, .. } = self else {
            return None;
        };
        match &**cause {
            PartError::File(e) => e.net(),
            PartError::Stream(StreamError::Net(e)) => Some(e),
            PartError::Stream(StreamError::Expired { answer, .. }) => answer.as_ref(),
            _ => None,
        }
    }
}

impl Cookies {
    /// `link` with the cookies there are now, for every request of the work
    /// that begins with it. They are handed on with it: to the page, to what is
    /// found there, and to the links that are found when those have expired.
    pub(crate) fn with(&self, link: SourceRequest) -> (SourceRequest, Sent) {
        let jar = self.now();
        let sent = Sent {
            jar: Some(jar.clone()),
            ..Sent::default()
        };
        if jar.is_empty() {
            // Nobody is asked, and the requests are as they always were.
            return (link, sent);
        }
        let brings_own = (link.headers.iter())
            .any(|(name, _)| name.trim().eq_ignore_ascii_case(COOKIE.as_str()));
        let own = brings_own.then(|| link.url.origin());
        let hop = HopHeaders::new(move |url, headers| {
            if own.as_ref().is_some_and(|own| *own == url.origin()) {
                // What came with the link is what a browser would send right
                // now, all of it. Also where it is not sent again, after a
                // redirect has led away and back: the server would see two
                // different logins in one download.
                return HeaderMap::new();
            }
            let Some(value) = header(&jar, url, headers) else {
                return HeaderMap::new();
            };
            HeaderMap::from_iter([(COOKIE, value)])
        });
        (link.each_hop(hop.then(&sent.watch())), sent)
    }

    /// Whether the user has changed nothing since work began that has `sent`
    /// these. Its links go on with what the jar had then, also with what was
    /// removed from it.
    pub(crate) fn are_still(&self, sent: &Sent) -> bool {
        // A change makes another jar of it.
        (sent.jar.as_ref()).is_some_and(|jar| Arc::ptr_eq(jar, &self.now()))
    }
}

fn server_of(url: &Url) -> Box<str> {
    url.origin().ascii_serialization().into()
}

/// The `Cookie` header for `url`, with those cookies that are in `headers`
/// already: an extractor's own, which win over saved ones of the same name.
/// `None` if the jar has nothing to add.
fn header(jar: &CookieJar, url: &Url, headers: &HeaderMap) -> Option<HeaderValue> {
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
    /// Gives nothing, and sees where a request goes and what it got from the
    /// one that is asked before this one.
    fn watch(&self) -> HopHeaders {
        let sent = self.clone();
        HopHeaders::new(move |url, headers| {
            // Only `header` above makes one like this. Those of a link or of
            // an extractor are ordinary text.
            let saved = headers.get(COOKIE).is_some_and(HeaderValue::is_sensitive);
            let server = server_of(url);
            let mut asked = sent.asked();
            if saved {
                asked.got_some.insert(server.clone());
            }
            asked.last = Some(server);
            HeaderMap::new()
        })
    }

    /// `link` for a look of its own, which others that go on at the same time
    /// are kept apart from. If no cookies go with it, there is nothing to see,
    /// and its requests are left alone.
    pub(crate) fn of_look(link: &SourceRequest) -> (SourceRequest, Self) {
        let sent = Self::default();
        let mut link = link.clone();
        if !link.each_hop.is_none() {
            link.each_hop = link.each_hop.then(&sent.watch());
        }
        (link, sent)
    }

    fn asked(&self) -> MutexGuard<'_, Asked> {
        // Nothing that runs under this lock can leave a half behind.
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The failure of a look at a page, with what it says about the saved
    /// cookies. An error status is that of a link. Who else wants a login, an
    /// extractor does not say: it is the server whose answer it has read last.
    pub(crate) fn failed(&self, error: ExtractError) -> Failure {
        let refused = error.http_url().map(server_of);
        let mut failure = Failure::from(error);
        if asks_for_login(&failure) {
            let asked = self.asked();
            let server = refused.as_ref().or(asked.last.as_ref());
            failure.facts.cookies_sent =
                server.is_some_and(|server| asked.got_some.contains(server));
        }
        failure
    }

    /// Whether `error` is a server that wants a login and had got saved
    /// cookies. Then they are of no use any more, or their user may not see
    /// this either. Those that another server got say nothing about that, and
    /// the parts of a download come from several at the same time: only the
    /// link that was refused tells whose answer this is.
    pub(crate) fn were_refused(&self, error: &impl OfServer) -> bool {
        let refused = error.net().filter(|e| {
            let status = e.status().map(|status| status.as_u16());
            status.is_some_and(wants_login)
        });
        let server = refused.and_then(NetError::url).map(server_of);
        server.is_some_and(|server| self.asked().got_some.contains(&server))
    }
}

fn asks_for_login(failure: &Failure) -> bool {
    failure.kind == FailureKind::SignInNeeded || failure.facts.status.is_some_and(wants_login)
}

fn wants_login(status: u16) -> bool {
    matches!(status, 401 | 403)
}

#[cfg(test)]
mod tests {
    use allmedia_assemble::{PartId, PartRole};
    use allmedia_cookies::CookieList;
    use allmedia_net::{Method, Request, StatusCode};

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
        assert!(noted.asked().got_some.is_empty());
        assert_eq!(sent(&link, to, &[]), ["sid=saved; lang=en"]);
        assert!(noted.asked().got_some.contains("https://example.com"));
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
        // Left behind on a way that led elsewhere and back.
        assert_eq!(sent(&link, "https://example.com/x", &[]), [""; 0]);
        // Another server, for all that a header knows.
        assert_eq!(sent(&link, "http://example.com/x", &[]), ["sid=saved"]);
    }

    #[test]
    fn only_who_refuses_counts() {
        let cookies = saved(&[("example.com", "FALSE", "sid", "saved")]);
        let (run, of_run) = cookies.with(link(&[]));
        let (own, other) = ("https://example.com/a", "https://cdn.example/b");
        let refused = |status, link: &str| NetError::Status {
            status,
            url: Url::parse(link).unwrap(),
        };
        let status = |link: &str| ExtractError::Net(refused(StatusCode::FORBIDDEN, link));
        // Links in the order they are asked, the error, and whether it is
        // about the saved login.
        for (asked, error, is_about_it) in [
            (vec![own], ExtractError::LoginRequired, true),
            (vec![other, own], ExtractError::LoginRequired, true),
            (vec![own, other], ExtractError::LoginRequired, false),
            // The link alone says it.
            (vec![], ExtractError::LoginRequired, false),
            // An error status has a link, whoever was asked after that.
            (vec![own, other], status(own), true),
            (vec![other, own], status(other), false),
            (vec![own], ExtractError::NotFound, false),
        ] {
            let (watched, look) = Sent::of_look(&run);
            for link in &asked {
                sent(&watched, link, &[]);
            }
            // Meanwhile the run gets pieces of the file.
            for link in [other, own] {
                sent(&run, link, &[]);
                let failure = look.failed(match &error {
                    ExtractError::Net(e) => status(e.url().unwrap().as_str()),
                    ExtractError::NotFound => ExtractError::NotFound,
                    _ => ExtractError::LoginRequired,
                });
                assert_eq!(failure.facts.cookies_sent, is_about_it, "{asked:?} {error}");
            }
        }
        // Of a run, the links have been asked in either order by now.
        let part = |cause: PartError| AssembleError::Part {
            part: PartId {
                index: 1,
                role: PartRole::Sound,
            },
            cause: Box::new(cause),
        };
        for last in [own, other] {
            sent(&run, last, &[]);
            for (link, status, is_about_it) in [
                (own, StatusCode::FORBIDDEN, true),
                (own, StatusCode::UNAUTHORIZED, true),
                (own, StatusCode::NOT_FOUND, false),
                (other, StatusCode::FORBIDDEN, false),
                (other, StatusCode::UNAUTHORIZED, false),
            ] {
                let e = || refused(status, link);
                let piece = StreamError::Expired {
                    piece: None,
                    status: status.as_u16(),
                    answer: Some(e()),
                };
                for says in [
                    of_run.were_refused(&EngineError::Net(e())),
                    of_run.were_refused(&part(EngineError::Net(e()).into())),
                    of_run.were_refused(&part(StreamError::Net(e()).into())),
                    of_run.were_refused(&part(piece.into())),
                ] {
                    assert_eq!(says, is_about_it, "{link} {status}, last {last}");
                }
            }
            assert!(!of_run.were_refused(&EngineError::LinkExpired));
        }
        // An extractor's own cookies are not the user's.
        let (watched, look) = Sent::of_look(&run);
        sent(&watched, own, &["sid=1"]);
        let failure = look.failed(ExtractError::LoginRequired);
        assert!(!failure.facts.cookies_sent);
        // Nobody watches where there are none.
        assert!(Sent::of_look(&link(&[])).0.each_hop.is_none());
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
