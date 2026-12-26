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
        let headers = request.headers_mut();
        for name in made.keys() {
            headers.remove(name);
        }
        for (name, value) in &made {
            headers.append(name, value.clone());
        }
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
        Method,
        header::{COOKIE, HeaderValue},
    };

    use super::*;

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
