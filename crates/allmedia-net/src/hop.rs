//! Headers that are made for each link a request goes to.

use std::{fmt, sync::Arc};

use reqwest::{Request, header::HeaderMap};
use url::Url;

type Maker = dyn Fn(&Url, &HeaderMap) -> HeaderMap + Send + Sync;

/// Asked for the headers that depend on where a request goes, such as the
/// cookies of a site: before the request is sent, and again for each link a
/// redirect leads to. What it gives goes to that one link. The next one gets
/// only what it is given itself, also if it is on the same server.
///
/// The default gives nothing, and requests are sent as they would be without
/// it.
///
/// ```
/// use allmedia_net::{HopHeaders, SendOptions, header};
///
/// let token = HopHeaders::new(|url, _| {
///     let mut headers = header::HeaderMap::new();
///     if url.host_str() == Some("files.example") {
///         headers.insert("X-Token", header::HeaderValue::from_static("abc"));
///     }
///     headers
/// });
/// let options = SendOptions::new().each_hop(&token);
/// ```
///
/// # What a hop is
///
/// Every time a request is sent, somebody is asked anew:
///
/// - After a redirect with the new link, whatever has changed in it. From
///   `https` to `http` the scheme tells that the way is an open one, and it is
///   up to who is asked to give nothing secret for it.
/// - When a request is repeated after a failure. It starts again from the first
///   link and from the headers it had, so what was given before is not there
///   twice, and what has ended or was taken back meanwhile is not sent again.
///
/// The exception is a server that turns out to want another version of HTTP:
/// it gets the same headers again right away.
///
/// # Two who have headers for the same link
///
/// A request has one `HopHeaders`. To have two asked, join them with
/// [`HopHeaders::then`]. The second gets to see what the first has given, among
/// the headers that are there already, and what it returns takes the place of
/// those with the same name. So it decides about a header both have something
/// for. With `Cookie`, of which a request may have only one, it has to return
/// the cookies it found together with its own.
#[derive(Clone, Default)]
pub struct HopHeaders(Option<Arc<Maker>>);

impl HopHeaders {
    /// `make` gets the link as the server will see it, so without a login and
    /// without the part behind `#`, and the headers that the request has for
    /// this link so far. A header it returns takes the place of those with
    /// the same name.
    ///
    /// It is called while the request is under way, so it has to be quick.
    pub fn new(make: impl Fn(&Url, &HeaderMap) -> HeaderMap + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(make)))
    }

    /// Asks this one first and then `next`, for each link. `next` gets the
    /// headers with those that this one gave, and has the last word.
    ///
    /// ```
    /// use allmedia_net::{HopHeaders, header::{COOKIE, HeaderMap, HeaderValue}};
    ///
    /// let saved = HopHeaders::new(|_, _| {
    ///     HeaderMap::from_iter([(COOKIE, HeaderValue::from_static("saved=1"))])
    /// });
    /// // Adds its own to those that are there.
    /// let from_server = HopHeaders::new(|_, headers| {
    ///     let there = headers.get(COOKIE).and_then(|there| there.to_str().ok());
    ///     let all = there.map_or("new=2".into(), |there| format!("{there}; new=2"));
    ///     HeaderMap::from_iter(all.parse().map(|all| (COOKIE, all)))
    /// });
    /// // `Cookie: saved=1; new=2`
    /// let both = saved.then(&from_server);
    /// ```
    pub fn then(&self, next: &Self) -> Self {
        let (Some(first), Some(second)) = (&self.0, &next.0) else {
            return if self.is_none() { next } else { self }.clone();
        };
        let (first, second) = (first.clone(), second.clone());
        Self::new(move |url, headers| {
            let mut made = first(url, headers);
            let mut so_far = headers.clone();
            replace(&mut so_far, &made);
            let last = second(url, &so_far);
            replace(&mut made, &last);
            made
        })
    }

    /// Whether there is nobody to ask.
    pub fn is_none(&self) -> bool {
        self.0.is_none()
    }

    /// Adds the headers for the link of `request` to it. [`Net`](crate::Net)
    /// does this for a request sent with
    /// [`SendOptions::each_hop`](crate::SendOptions::each_hop). This is for
    /// one that is sent in another way, such as
    /// [`Net::send_once`](crate::Net::send_once), whose caller follows the
    /// redirects.
    pub fn add_to(&self, request: &mut Request) {
        let Some(make) = &self.0 else {
            return;
        };
        let mut link = request.url().clone();
        link.set_fragment(None);
        crate::link::remove_login(&mut link);
        let mut made = make(&link, request.headers());
        for value in made.values_mut() {
            // They may be secrets. This keeps them out of `Debug` texts, and
            // out of the tables HTTP/2 keeps for a connection.
            value.set_sensitive(true);
        }
        replace(request.headers_mut(), &made);
    }
}

/// Puts `new` into `headers`, in the place of those with the same name.
fn replace(headers: &mut HeaderMap, new: &HeaderMap) {
    for name in new.keys() {
        headers.remove(name);
    }
    for (name, value) in new {
        headers.append(name, value.clone());
    }
}

/// Says only whether there is somebody to ask.
impl fmt::Debug for HopHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.0 {
            Some(_) => "HopHeaders(..)",
            None => "HopHeaders(none)",
        })
    }
}

/// Two are equal if they are copies of one.
impl PartialEq for HopHeaders {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl Eq for HopHeaders {}

#[cfg(test)]
mod tests {
    use reqwest::{
        Method, StatusCode,
        header::{ACCEPT, COOKIE, HeaderValue},
    };

    use super::*;
    use crate::{SendOptions, redirect::Kept};

    fn request(link: &str) -> Request {
        Request::new(Method::GET, Url::parse(link).unwrap())
    }

    #[test]
    fn nobody_to_ask_changes_nothing() {
        let mut request = request("https://me:pass@files.example/a#t");
        request
            .headers_mut()
            .insert(COOKIE, "own=1".parse().unwrap());
        let (url, headers) = (request.url().clone(), request.headers().clone());
        HopHeaders::default().add_to(&mut request);
        assert_eq!(request.url(), &url);
        assert_eq!(request.headers(), &headers);
    }

    #[test]
    fn what_is_given_takes_the_place_of_what_was_there() {
        let hop = HopHeaders::new(|url, headers| {
            assert_eq!(url.as_str(), "https://files.example/a?b");
            let own = headers[COOKIE].to_str().unwrap();
            let both = format!("{own}; jar=hunter2");
            HeaderMap::from_iter([(COOKIE, both.parse().unwrap())])
        });
        let mut request = request("https://me:pass@files.example/a?b#t");
        request
            .headers_mut()
            .insert(COOKIE, "own=1".parse().unwrap());
        (request.headers_mut()).insert("x-other", HeaderValue::from_static("stays"));
        hop.add_to(&mut request);
        let cookies: Vec<_> = request.headers().get_all(COOKIE).iter().collect();
        assert_eq!(cookies, ["own=1; jar=hunter2"]);
        assert_eq!(request.headers()["x-other"], "stays");
        assert!(!format!("{request:?} {hop:?}").contains("hunter2"));
    }

    /// Gives `name=here` as a cookie, behind those that are there.
    fn adds(name: &'static str) -> HopHeaders {
        HopHeaders::new(move |url, headers| {
            let mut all: Vec<_> = (headers.get_all(COOKIE).iter())
                .map(|value| value.to_str().unwrap().to_owned())
                .collect();
            all.push(format!("{name}={}", url.scheme()));
            HeaderMap::from_iter([(COOKIE, all.join("; ").parse().unwrap())])
        })
    }

    #[test]
    fn the_second_of_two_sees_what_the_first_gave() {
        let other = HopHeaders::new(|_, headers| {
            assert_eq!(headers[COOKIE], "own=1; a=https");
            HeaderMap::from_iter([(ACCEPT, HeaderValue::from_static("*/*"))])
        });
        for (both, cookies) in [
            (adds("a").then(&adds("b")), "own=1; a=https; b=https"),
            (adds("b").then(&adds("a")), "own=1; b=https; a=https"),
            (adds("a").then(&other), "own=1; a=https"),
            (adds("a").then(&HopHeaders::default()), "own=1; a=https"),
            (HopHeaders::default().then(&adds("a")), "own=1; a=https"),
        ] {
            let mut request = request("https://files.example/a");
            request
                .headers_mut()
                .insert(COOKIE, "own=1".parse().unwrap());
            both.add_to(&mut request);
            let sent: Vec<_> = request.headers().get_all(COOKIE).iter().collect();
            assert_eq!(sent, [cookies]);
        }
        let nobody = HopHeaders::default();
        assert!(nobody.then(&nobody).is_none());
    }

    /// In the order [`Net`](crate::Net) does it.
    #[test]
    fn from_https_to_http_the_first_links_headers_stay_behind() {
        let hop = adds("jar");
        let mut first = request("https://files.example/a");
        first.headers_mut().insert(COOKIE, "own=1".parse().unwrap());
        let kept = Kept::of(&first);
        hop.add_to(&mut first);
        assert_eq!(first.headers()[COOKIE], "own=1; jar=https");

        let to = Url::parse("http://files.example/a").unwrap();
        let options = SendOptions::new().each_hop(&hop);
        let mut second = kept.redirected(StatusCode::FOUND, to, &options).unwrap();
        assert_eq!(second.headers().get(COOKIE), None);
        hop.add_to(&mut second);
        assert_eq!(second.headers()[COOKIE], "jar=http");
    }

    #[test]
    fn copies_are_equal() {
        let hop = HopHeaders::new(|_, _| HeaderMap::new());
        let other = HopHeaders::new(|_, _| HeaderMap::new());
        assert_eq!(hop, hop.clone());
        assert_ne!(hop, other);
        assert_ne!(hop, HopHeaders::default());
        assert_eq!(HopHeaders::default(), HopHeaders::default());
        assert!(HopHeaders::default().is_none() && !hop.is_none());
    }
}
