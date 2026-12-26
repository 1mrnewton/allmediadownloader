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

/// Whether what follows the path of `url` has an `@` in it.
///
/// A password with a `#` or a `?` in it, not encoded, ends the part of a link
/// that names the server: `me:pa#ss@host/f`. What is before that sign is then
/// not what it is read as, and what is behind it is the rest of the password.
fn may_hold_a_login(url: &Url) -> bool {
    let has_at = |part: Option<&str>| part.is_some_and(|part| part.contains('@'));
    has_at(url.query()) || has_at(url.fragment())
}

fn has_login(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

impl fmt::Display for ShortUrl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self(url) = self;
        if url.cannot_be_a_base() {
            // What is behind the last `@` may be the host, or part of an
            // address in the query. Nothing here is sure to be harmless.
            if url.scheme() != "magnet" && may_hold_a_login(url) {
                return f.write_str("…");
            }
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
        // `https://me:12#ss@host/` is read as the host `me` and the port 12.
        // With a path before the `#` it can't be: a `/` ends the server too.
        // A `socks5` link and the like has no path where an `https` one gets
        // a `/`.
        let is_cut = matches!(url.path(), "" | "/") && may_hold_a_login(url);
        write!(f, "{}:", url.scheme())?;
        match url.host_str() {
            // `me:p@ss#x@host`: what is read as the host is of the password.
            Some(_) if is_cut && has_login(url) => return f.write_str("//…"),
            Some(host) => write!(f, "//{host}")?,
            None => {}
        }
        match url.port() {
            Some(_) if is_cut => f.write_str(":…")?,
            Some(port) => write!(f, ":{port}")?,
            None => {}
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
    fn a_password_with_a_sign_that_ends_the_host_is_left_out() {
        for link in [
            "me:pa#ss@files.example/f",
            "me:pa?ss@files.example/f?sig=abc",
            "me:#pass@files.example/f",
            "me:p@a#ss@files.example/f",
            "me:pa#s@s?s@files.example/f#t=1",
        ] {
            assert_eq!(short(link), "…", "{link}");
        }
        for link in ["https://me:12#ss@files.example/", "http://me:12?ss@h/f"] {
            let shown = short(link);
            assert!(shown.ends_with("://me:…/"), "{shown}");
        }
        for link in [
            "socks5://me:12#ss@proxy.example:1080",
            "socks5://me:12?ss@proxy.example:1080",
        ] {
            assert_eq!(short(link), "socks5://me:…", "{link}");
        }
        for link in ["https://me:p@ss#x@h/", "socks5://me:p@12:34?x@h:1080"] {
            let shown = short(link);
            assert!(shown.ends_with("://…"), "{shown}");
        }
        assert_eq!(
            short("socks5://proxy.example:1080"),
            "socks5://proxy.example:1080"
        );
        // An address in a query is nothing unusual, and the link stays clear.
        assert_eq!(
            short("https://files.example:8443/f?for=me@mail.example"),
            "https://files.example:8443/f"
        );
        assert_eq!(
            short("https://files.example/?for=me@mail.example"),
            "https://files.example/"
        );
        assert_eq!(short("magnet:?xt=urn:btih:1&dn=me@home"), "magnet:");
    }

    #[test]
    fn a_link_that_is_a_file_is_cut_short() {
        assert_eq!(short("data:,hello"), "data:,hello");
        let long = short(&format!("data:,{}", "x".repeat(5000)));
        assert_eq!(long, format!("data:,{}…", "x".repeat(MAX_OPAQUE - 1)));
    }
}
