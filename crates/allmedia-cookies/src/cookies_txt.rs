//! The Netscape `cookies.txt` format.
//!
//! One cookie to a line, seven fields with tabs between them: domain, whether
//! hosts under it get the cookie, path, whether it is secure, expiry date in
//! seconds since 1970, name, value.

use crate::{Cookie, CookieList, Error, Place, Reason, cookie::Fields, time};

/// Marks a cookie that scripts can't see. It is what is left of a comment
/// sign in front of the domain, so that older readers skip the line.
const HTTP_ONLY: &str = "#HttpOnly_";

pub(crate) fn read(bytes: &[u8]) -> Result<CookieList, Error> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut list = CookieList::default();
    for (index, line) in bytes.split(|&byte| byte == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Some(read) = read_line(line) {
            list.push(Place::Line(index + 1), read);
        }
        if list.cookies().len() > CookieList::MAX_COOKIES {
            let limit = CookieList::MAX_COOKIES;
            return Err(Error::TooManyCookies { limit });
        }
    }
    Ok(list)
}

/// `None` for a line that is blank or a comment.
fn read_line(line: &[u8]) -> Option<Result<Cookie, Reason>> {
    let (line, http_only) = match line.strip_prefix(HTTP_ONLY.as_bytes()) {
        Some(rest) => (rest, true),
        None if line.starts_with(b"#") || line.trim_ascii().is_empty() => return None,
        None => (line, false),
    };
    Some(match std::str::from_utf8(line) {
        Ok(line) => read_cookie(line, http_only),
        Err(_) => Err(Reason::NotText),
    })
}

fn read_cookie(line: &str, http_only: bool) -> Result<Cookie, Reason> {
    let mut fields = [""; 7];
    let mut count = 0;
    for field in line.split('\t') {
        *fields.get_mut(count).ok_or(Reason::Fields)? = field;
        count += 1;
    }
    // Six: an empty value at the end, and the tab before it was cut off.
    if count < 6 {
        return Err(Reason::Fields);
    }
    let [domain, under_it, path, secure, expires, name, value] = fields;
    let under_it = flag(under_it)?;
    Cookie::new(&Fields {
        name,
        value,
        domain,
        // Browsers put a dot in front of the domain of a cookie that is for
        // all its hosts. Some programs that write these files keep the dot
        // and get the flag wrong, so either of the two will do.
        host_only: !under_it && !domain.starts_with('.'),
        path: if path.is_empty() { "/" } else { path },
        secure: flag(secure)?,
        http_only,
        expires: expiry(expires)?,
    })
}

fn flag(text: &str) -> Result<bool, Reason> {
    if text.eq_ignore_ascii_case("TRUE") {
        Ok(true)
    } else if text.eq_ignore_ascii_case("FALSE") {
        Ok(false)
    } else {
        Err(Reason::Flag)
    }
}

/// `None` for a session cookie: no date, or 0. In milliseconds.
fn expiry(text: &str) -> Result<Option<u64>, Reason> {
    if text.is_empty() {
        return Ok(None);
    }
    let (seconds, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !is_number(seconds) || !is_number(fraction) {
        return Err(Reason::Expiry);
    }
    // Digits that don't fit are a date that never comes.
    let seconds = seconds.parse::<u64>().unwrap_or(u64::MAX);
    Ok((seconds != 0).then(|| seconds.saturating_mul(1000).min(time::MAX)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_dates() {
        for session in ["", "0", "0.0", "000"] {
            assert_eq!(expiry(session), Ok(None), "{session}");
        }
        assert_eq!(expiry("1798195200"), Ok(Some(1_798_195_200_000)));
        assert_eq!(expiry("1798195200.75"), Ok(Some(1_798_195_200_000)));
        assert_eq!(expiry("9223372036854775807"), Ok(Some(time::MAX)));
        assert_eq!(expiry(&"9".repeat(500)), Ok(Some(time::MAX)));
        for bad in ["-1", "+1", "1e9", "never", "1.", ".5", "1.2.3", " 1"] {
            assert_eq!(expiry(bad), Err(Reason::Expiry), "{bad}");
        }
    }
}
