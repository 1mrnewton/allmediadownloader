use std::fmt;

use url::Url;

/// A link as it may be shown and logged: scheme, host, port and path. That is
/// enough to recognise it, without the parts that can hold secrets (user name,
/// password, query, fragment).
///
/// Every message of [`NetError`](crate::NetError) names links this way. Use it
/// for messages of your own.
///
/// ```
/// use allmedia_net::{Url, shown};
///
/// let link = Url::parse("https://me:pass@cdn.example/a.mp4?sig=abc#t=1").unwrap();
/// assert_eq!(shown(&link), "https://cdn.example/a.mp4");
/// ```
pub fn shown(url: &Url) -> String {
    ShortUrl(url).to_string()
}

/// Takes the user name and password out of `url`.
pub(crate) fn remove_login(url: &mut Url) {
    // These fail only for links that can't have one.
    let _ = url.set_username("");
    let _ = url.set_password(None);
}

/// Prints a link as [`shown`] does, also as `Debug`.
pub(crate) struct ShortUrl<'a>(pub(crate) &'a Url);

/// What is printed of a link that has no host, at most. The rest of a `data:`
/// link is a whole file.
const MAX_OPAQUE: usize = 64;

impl fmt::Display for ShortUrl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(url) = self;
        if url.cannot_be_a_base() {
            // `me:pass@host/file`, typed without `https://`, is read as a link
            // of the scheme `me`.
            if let Some((_, rest)) = url.path().rsplit_once('@') {
                return write!(f, "…@{rest}");
            }
            write!(f, "{}:", url.scheme())?;
            return match url.path().char_indices().nth(MAX_OPAQUE) {
                Some((end, _)) => write!(f, "{}…", &url.path()[..end]),
                None => f.write_str(url.path()),
            };
        }
        write!(f, "{}:", url.scheme())?;
        if let Some(host) = url.host_str() {
            write!(f, "//{host}")?;
        }
        if let Some(port) = url.port() {
            write!(f, ":{port}")?;
        }
        f.write_str(url.path())
    }
}

impl fmt::Debug for ShortUrl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(url: &str) -> String {
        shown(&Url::parse(url).unwrap())
    }

    #[test]
    fn leaves_out_what_can_be_secret() {
        assert_eq!(
            short("https://me:pass@cdn.example.com:8443/a/b.mp4?sig=abc#t=1"),
            "https://cdn.example.com:8443/a/b.mp4"
        );
        assert_eq!(short("http://[::1]:80/x?y"), "http://[::1]/x");
        assert_eq!(
            short("magnet:?xt=urn:btih:1&tr=http://t/?passkey=2"),
            "magnet:"
        );
    }

    #[test]
    fn a_login_without_a_scheme_is_left_out() {
        for link in [
            "me:pass@files.example/f?sig=abc",
            "me:p@ss@files.example/f#t=1",
        ] {
            assert_eq!(short(link), "…@files.example/f");
        }
        assert_eq!(short("files.example:8080/f?k=1"), "files.example:8080/f");
    }

    #[test]
    fn a_link_that_is_a_file_is_cut_short() {
        assert_eq!(short("data:,hello"), "data:,hello");
        let long = short(&format!("data:,{}", "x".repeat(5000)));
        assert_eq!(long, format!("data:,{}…", "x".repeat(MAX_OPAQUE - 1)));
    }
}
