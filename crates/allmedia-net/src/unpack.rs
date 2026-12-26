//! Unpacking pages.
//!
//! `reqwest` unpacks replies too, but for all requests of a client or for none.
//! Pages want it and files must not have it. Two clients would do, if each did
//! not keep its own open connections: after a page has been read, its
//! connection would stay open where the request for a file can't use it, and a
//! server that allows one for each visitor would turn the file away.

use std::{
    convert::Infallible,
    future::{Ready, ready},
    task::{Context, Poll},
};

use http::HeaderValue;
use reqwest::{
    Body, Request, Response, ResponseBuilderExt,
    header::{ACCEPT_ENCODING, CONTENT_ENCODING, RANGE},
};
use tower_http::decompression::Decompression;
use tower_service::Service;

/// Tells the server that the reply may be packed, unless the request says
/// something about that itself. Not for a part: a server might pack only that.
pub(crate) fn offer(request: &mut Request) {
    let headers = request.headers_mut();
    if !headers.contains_key(RANGE) {
        let entry = headers.entry(ACCEPT_ENCODING);
        entry.or_insert(HeaderValue::from_static("gzip"));
    }
}

/// `reply` with its body unpacked while it is read, if it is packed. Then the
/// headers about that are gone, and so is the length.
pub(crate) async fn unpacked(reply: Response) -> Response {
    if !reply.headers().contains_key(CONTENT_ENCODING) {
        return reply;
    }
    let url = reply.url().clone();
    let mut unpacking = Decompression::new(Given(Some(reply.into()))).gzip(true);
    let Ok(reply) = unpacking.call(http::Request::new(())).await;
    let (parts, body) = reply.into_parts();
    // The only way to give it back its link is to build it with that.
    let built = http::Response::builder().url(url).body(Body::wrap(body));
    let mut reply = built.expect("a link is all it was given");
    *reply.status_mut() = parts.status;
    *reply.version_mut() = parts.version;
    *reply.headers_mut() = parts.headers;
    reply.into()
}

/// A service whose answer is there already: what [`Decompression`] works on.
struct Given(Option<http::Response<Body>>);

impl Service<http::Request<()>> for Given {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: http::Request<()>) -> Self::Future {
        ready(Ok(self.0.take().expect("it is asked once")))
    }
}

#[cfg(test)]
mod tests {
    use reqwest::{Method, StatusCode, Version};
    use url::Url;

    use super::*;

    #[test]
    fn a_page_may_come_packed_unless_the_request_says_otherwise() {
        let link = Url::parse("https://site.example/").unwrap();
        for (given, sent) in [
            (None, Some("gzip")),
            (Some((ACCEPT_ENCODING, "identity")), Some("identity")),
            (Some((RANGE, "bytes=0-9")), None),
        ] {
            let mut request = Request::new(Method::GET, link.clone());
            if let Some((name, value)) = given {
                let value = HeaderValue::from_static(value);
                request.headers_mut().insert(name, value);
            }
            offer(&mut request);
            let accepted = request.headers().get(ACCEPT_ENCODING);
            assert_eq!(accepted.map(|v| v.to_str().unwrap()), sent);
        }
    }

    #[tokio::test]
    async fn only_what_is_about_the_packing_changes() {
        let link = Url::parse("https://site.example/page").unwrap();
        // "hello", packed.
        let body: &[u8] =
            b"\x1f\x8b\x08\0\0\0\0\0\x02\x03\xcb\x48\xcd\xc9\xc9\x07\0\x86\xa6\x10\x36\x05\0\0\0";
        let reply = http::Response::builder()
            .status(404)
            .version(Version::HTTP_2)
            .header("Content-Encoding", "gzip")
            .header("Set-Cookie", "a=1")
            .url(link.clone())
            .body(body)
            .unwrap();
        let reply = unpacked(reply.into()).await;
        assert_eq!(reply.status(), StatusCode::NOT_FOUND);
        assert_eq!(reply.version(), Version::HTTP_2);
        assert_eq!(*reply.url(), link);
        let names: Vec<_> = reply.headers().keys().map(|k| k.as_str()).collect();
        assert_eq!(names, ["set-cookie"]);
        assert_eq!(reply.text().await.unwrap(), "hello");
    }
}
