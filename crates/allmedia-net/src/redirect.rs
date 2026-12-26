//! Following redirects.
//!
//! [`Net`](crate::Net) sends the request to each new link itself instead of
//! leaving that to `reqwest`, for two reasons. `reqwest` takes a `Referer`
//! along to other sites. And it treats the proxy's login like one for the
//! first site, so a proxy that wants a login refuses the second request.

use std::time::Instant;

use reqwest::{
    Client, Method, Request, Response, StatusCode,
    header::{
        CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderName, LOCATION, TRANSFER_ENCODING,
    },
    redirect::Policy,
};
use url::Url;

use crate::SendOptions;

tokio::task_local! {
    /// How many redirects led to the request being sent in this task. Set by
    /// [`execute`] only.
    static FOLLOWED: usize;
}

/// The headers that describe a body.
const ABOUT_THE_BODY: [HeaderName; 4] = [
    CONTENT_ENCODING,
    CONTENT_LENGTH,
    CONTENT_TYPE,
    TRANSFER_ENCODING,
];

/// Allows `max` redirects. Those of [`execute`] are handed back to it.
pub(crate) fn policy(max: usize) -> Policy {
    let limited = Policy::limited(max);
    Policy::custom(move |attempt| match FOLLOWED.try_get() {
        Ok(followed) if followed < max => attempt.stop(),
        Ok(_) => attempt.error("too many redirects"),
        // A request that was sent through `Net::client` directly.
        Err(_) => limited.redirect(attempt),
    })
}

/// Sends one request and returns the reply, also if that is a redirect.
/// `followed` redirects led to it; one more than allowed is an error.
pub(crate) async fn execute(
    client: &Client,
    request: Request,
    followed: usize,
) -> reqwest::Result<Response> {
    FOLLOWED.scope(followed, client.execute(request)).await
}

/// The link `reply` redirects to, whatever its scheme. `from` is the link it
/// was asked for with.
pub(crate) fn target(reply: &Response, from: &Url) -> Option<Url> {
    match reply.status() {
        StatusCode::MOVED_PERMANENTLY
        | StatusCode::FOUND
        | StatusCode::SEE_OTHER
        | StatusCode::TEMPORARY_REDIRECT
        | StatusCode::PERMANENT_REDIRECT => {}
        _ => return None,
    }
    let location = reply.headers().get(LOCATION)?;
    let location = std::str::from_utf8(location.as_bytes()).ok()?;
    from.join(location).ok()
}

/// A request that is about to be sent, kept in case it is redirected.
pub(crate) struct Kept {
    request: Request,
    /// The body is missing here, because it can be read only once.
    without_body: bool,
    since: Instant,
}

impl Kept {
    pub(crate) fn of(request: &Request) -> Self {
        let whole = request.try_clone();
        Self {
            without_body: whole.is_none(),
            request: whole.unwrap_or_else(|| {
                let mut copy = Request::new(request.method().clone(), request.url().clone());
                *copy.headers_mut() = request.headers().clone();
                *copy.timeout_mut() = request.timeout().copied();
                *copy.version_mut() = request.version();
                copy
            }),
            since: Instant::now(),
        }
    }

    /// The same request once more. `None` if its body can't be sent again.
    pub(crate) fn again(&self) -> Option<Request> {
        self.request.try_clone().filter(|_| !self.without_body)
    }

    /// The request to send after a redirect with `status` to `to`. `None` if
    /// its body would have to be sent again and can't be.
    ///
    /// If `to` is on another origin, the headers that are not for that one
    /// are taken out ([`SendOptions::for_origin`]). They are gone for good:
    /// what follows is made from the request returned here.
    pub(crate) fn redirected(
        self,
        status: StatusCode,
        to: Url,
        options: &SendOptions,
    ) -> Option<Request> {
        let Self {
            mut request,
            without_body,
            since,
        } = self;

        // A 303 says that the answer to the request is found at `to`. So do
        // a 301 and a 302 to a POST, by custom. Others ask for the same again.
        let post = *request.method() == Method::POST;
        let see_other = match status {
            StatusCode::SEE_OTHER => true,
            StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND => post,
            _ => false,
        };
        if see_other {
            if *request.method() != Method::HEAD {
                *request.method_mut() = Method::GET;
            }
            *request.body_mut() = None;
            remove(&mut request, &ABOUT_THE_BODY);
        } else if without_body {
            return None;
        }

        if to.origin() != request.url().origin() {
            let stay: Vec<_> = (request.headers().keys())
                .filter(|name| options.stays(name))
                .cloned()
                .collect();
            remove(&mut request, &stay);
        }
        *request.url_mut() = to;

        // The time allowed is for all of it.
        if let Some(timeout) = request.timeout_mut() {
            *timeout = timeout.saturating_sub(since.elapsed());
        }
        Some(request)
    }
}

fn remove(request: &mut Request, names: &[HeaderName]) {
    for name in names {
        request.headers_mut().remove(name);
    }
}

#[cfg(test)]
mod tests {
    use reqwest::header::{AUTHORIZATION, COOKIE, HeaderValue, PROXY_AUTHORIZATION, REFERER};

    use super::*;

    const FOR_ONE_ORIGIN: [HeaderName; 5] = [
        AUTHORIZATION,
        COOKIE,
        PROXY_AUTHORIZATION,
        REFERER,
        HeaderName::from_static("x-own"),
    ];

    fn request(method: Method, url: &str) -> Request {
        let mut request = Request::new(method, Url::parse(url).unwrap());
        for name in FOR_ONE_ORIGIN.into_iter().chain([CONTENT_TYPE]) {
            let value = HeaderValue::from_static("x");
            request.headers_mut().insert(name, value);
        }
        request
    }

    fn redirected(request: &Request, status: StatusCode, to: &str) -> Option<Request> {
        let options = SendOptions::new().for_origin(["X-Own"]);
        Kept::of(request).redirected(status, Url::parse(to).unwrap(), &options)
    }

    #[test]
    fn what_was_meant_for_one_origin_stays_there() {
        let from = request(Method::GET, "https://files.example/a");
        for (to, same) in [
            ("https://files.example/b?c", true),
            ("https://files.example:443/b", true),
            ("https://FILES.example/b", true),
            ("https://cdn.files.example/a", false),
            ("https://files.example:8443/a", false),
            ("http://files.example/a", false),
        ] {
            let next = redirected(&from, StatusCode::FOUND, to).unwrap();
            for name in FOR_ONE_ORIGIN {
                assert_eq!(next.headers().contains_key(&name), same, "{name} to {to}");
            }
            assert!(next.headers().contains_key(CONTENT_TYPE));
        }
    }

    #[test]
    fn method_and_body_follow_the_status() {
        let to = "https://files.example/b";
        for (method, status, next_method, body) in [
            (
                Method::POST,
                StatusCode::MOVED_PERMANENTLY,
                Method::GET,
                false,
            ),
            (Method::POST, StatusCode::FOUND, Method::GET, false),
            (Method::POST, StatusCode::SEE_OTHER, Method::GET, false),
            (
                Method::POST,
                StatusCode::TEMPORARY_REDIRECT,
                Method::POST,
                true,
            ),
            (
                Method::POST,
                StatusCode::PERMANENT_REDIRECT,
                Method::POST,
                true,
            ),
            (Method::PUT, StatusCode::FOUND, Method::PUT, true),
            (Method::PUT, StatusCode::SEE_OTHER, Method::GET, false),
            (Method::HEAD, StatusCode::SEE_OTHER, Method::HEAD, false),
        ] {
            let mut from = request(method.clone(), "https://files.example/a");
            *from.body_mut() = Some("a=1".into());
            let next = redirected(&from, status, to).unwrap();
            assert_eq!(*next.method(), next_method, "{method} {status}");
            assert_eq!(next.body().is_some(), body, "{method} {status}");
            assert_eq!(
                next.headers().contains_key(CONTENT_TYPE),
                body,
                "{method} {status}"
            );
            assert_eq!(next.url().as_str(), to);
        }
    }

    #[test]
    fn a_body_that_is_gone_is_not_left_out_in_silence() {
        let kept = || Kept {
            without_body: true,
            ..Kept::of(&request(Method::POST, "https://files.example/a"))
        };
        let to = Url::parse("https://files.example/b").unwrap();
        let again = StatusCode::TEMPORARY_REDIRECT;
        let options = SendOptions::new();
        assert!(kept().redirected(again, to.clone(), &options).is_none());
        assert!(
            kept()
                .redirected(StatusCode::SEE_OTHER, to, &options)
                .is_some()
        );
        assert!(kept().again().is_none());
    }
}
