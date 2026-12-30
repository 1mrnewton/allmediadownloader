//! What one process asks of another, and the limits on it.
//!
//! Headers can hold cookies and links can hold logins and tokens, so none of
//! these types shows them in its `Debug` output.

use std::{error::Error, fmt};

use serde::{Deserialize, Deserializer, Serialize, de::IgnoredAny};

use crate::{Cookie, cookie, link, message::LeftOut};

/// The most links in one [`Request::Add`].
pub const MAX_LINKS: usize = 1000;
/// The most headers of one link.
pub const MAX_HEADERS: usize = 64;
/// The longest link, in bytes. Magnet links with many trackers and signed
/// links with a policy in them are long.
pub const MAX_URL: usize = 16 * 1024;
/// The longest page title, in bytes.
pub const MAX_TITLE: usize = 2 * 1024;
/// The longest suggested file name, in bytes.
pub const MAX_FILE_NAME: usize = 1024;
/// The longest header name, in bytes.
pub const MAX_HEADER_NAME: usize = 256;
/// The longest header value, in bytes.
pub const MAX_HEADER_VALUE: usize = 32 * 1024;

/// What a second launch, or the browser's native host, asks of the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum Request {
    /// Bring the window to the front.
    Show,
    /// Take these links.
    Add { links: Vec<Link> },
    /// Ask the user whether to keep these cookies of one site. They come from
    /// the browser extension, whose user has asked it to hand them over. From
    /// anybody else the listener refuses them.
    Cookies {
        /// The host of the page that the user was on.
        site: String,
        cookies: Vec<Cookie>,
    },
    /// Is anybody there? The listener answers this one itself.
    Ping,
}

impl Request {
    /// An [`Request::Add`] of plain links.
    pub fn add<S: Into<String>>(urls: impl IntoIterator<Item = S>) -> Self {
        Self::Add {
            links: urls.into_iter().map(Link::new).collect(),
        }
    }

    /// Whether the app can take the request, or at least one of its links.
    /// Both sides check: the sender for a clear error, the receiver because
    /// it trusts nobody. What is wrong with single links is in the reply
    /// ([`crate::Reply::AcceptedWithout`]).
    pub fn check(&self) -> Result<(), Problem> {
        let links = match self {
            Self::Add { links } => links,
            Self::Cookies { site, cookies } => return cookie::check(site, cookies),
            Self::Show | Self::Ping => return Ok(()),
        };
        if links.is_empty() {
            return Err(Problem::NoLinks);
        }
        if links.len() > MAX_LINKS {
            return Err(Problem::TooMany {
                what: "links",
                max: MAX_LINKS,
            });
        }
        let mut first = None;
        for link in links {
            match link.check() {
                Ok(()) => return Ok(()),
                Err(problem) => first = first.or(Some(problem)),
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// The request without the links that the app can't take, and what is
    /// wrong with those.
    pub(crate) fn sorted(self) -> Result<(Self, Vec<LeftOut>), Problem> {
        self.check()?;
        let Self::Add { links } = self else {
            return Ok((self, Vec::new()));
        };
        let mut good = Vec::with_capacity(links.len());
        let mut left_out = Vec::new();
        for (index, link) in links.into_iter().enumerate() {
            match link.check() {
                Ok(()) => good.push(link),
                Err(problem) => left_out.push(LeftOut {
                    number: index + 1,
                    message: problem.to_string(),
                }),
            }
        }
        Ok((Self::Add { links: good }, left_out))
    }

    /// The request's name, for the log.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::Add { .. } => "add",
            Self::Cookies { .. } => "cookies",
            Self::Ping => "ping",
        }
    }
}

/// How the browser extension came by a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// It was seen while a player of the page loaded it. What the user wants
    /// is the page's video, and this is one way to it.
    Caught,
    /// The user picked this very link on the page.
    Chosen,
    /// The browser had begun to download it.
    Download,
}

/// One link to download, with what the browser knows about it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// A web address, a magnet link, or whatever else the app takes as a
    /// command line argument.
    pub url: String,
    /// `None` if nobody says so: it was typed, or it comes from a build that
    /// knows no kinds or more of them.
    #[serde(
        default,
        deserialize_with = "if_known",
        skip_serializing_if = "Option::is_none"
    )]
    pub kind: Option<LinkKind>,
    /// The page the link was found on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_title: Option<String>,
    /// The headers the browser sent for this link.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<Header>,
    /// A suggestion from outside: the app must make it safe before using it
    /// as a file name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
}

impl Link {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            kind: None,
            page_url: None,
            page_title: None,
            headers: Vec::new(),
            file_name: None,
        }
    }

    /// The link as it may be logged: scheme and host, without login, path,
    /// query and fragment.
    pub fn shown(&self) -> String {
        link::shown(&self.url)
    }

    fn check(&self) -> Result<(), Problem> {
        if self.url.trim().is_empty() {
            return Err(Problem::Invalid { what: "a link" });
        }
        check_text("a link", &self.url, MAX_URL, char::is_control)?;
        if let Some(url) = &self.page_url {
            check_text("a page link", url, MAX_URL, char::is_control)?;
        }
        if let Some(title) = &self.page_title {
            // Titles come with line breaks and tabs in them.
            check_text("a page title", title, MAX_TITLE, |c| c == '\0')?;
        }
        if let Some(name) = &self.file_name {
            check_text("a file name", name, MAX_FILE_NAME, char::is_control)?;
        }
        if self.headers.len() > MAX_HEADERS {
            return Err(Problem::TooMany {
                what: "headers",
                max: MAX_HEADERS,
            });
        }
        self.headers.iter().try_for_each(Header::check)
    }
}

impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        /// Stands for a text that is there and not shown.
        fn there<T>(value: &Option<T>) -> Option<Hidden> {
            value.as_ref().map(|_| Hidden)
        }
        f.debug_struct("Link")
            .field("url", &format_args!("{}", self.shown()))
            .field("kind", &self.kind)
            .field("page_url", &self.page_url.as_deref().map(link::shown))
            .field("page_title", &there(&self.page_title))
            .field("headers", &self.headers)
            .field("file_name", &there(&self.file_name))
            .finish()
    }
}

/// A request header.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub name: String,
    pub value: String,
}

impl Header {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }

    fn check(&self) -> Result<(), Problem> {
        check_text("a header name", &self.name, MAX_HEADER_NAME, |_| false)?;
        if !is_header_name(&self.name) {
            return Err(Problem::Invalid {
                what: "a header name",
            });
        }
        // A line break would smuggle in another header.
        check_text("a header value", &self.value, MAX_HEADER_VALUE, |c| {
            matches!(c, '\r' | '\n' | '\0')
        })
    }
}

impl fmt::Debug for Header {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Something else than a name may have a value in it.
        let name = if is_header_name(&self.name) {
            &self.name
        } else {
            "…"
        };
        write!(f, "{name}: …")
    }
}

/// Reads a part that only helps. What can't be understood of it counts as left
/// out, so that it never costs the request.
pub(crate) fn if_known<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Part<T> {
        Known(T),
        Other(IgnoredAny),
    }
    Ok(match Part::deserialize(deserializer)? {
        Part::Known(part) => Some(part),
        Part::Other(_) => None,
    })
}

struct Hidden;

impl fmt::Debug for Hidden {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("…")
    }
}

/// The characters HTTP allows in the name of a header.
fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

pub(crate) fn check_text(
    what: &'static str,
    text: &str,
    max: usize,
    refused: impl Fn(char) -> bool,
) -> Result<(), Problem> {
    if text.len() > max {
        return Err(Problem::TooLong { what, max });
    }
    if text.contains(refused) {
        return Err(Problem::Invalid { what });
    }
    Ok(())
}

/// Why a request can't be sent or taken. Says what is wrong, never with which
/// text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Problem {
    /// An `Add` without a link.
    NoLinks,
    /// A [`Request::Cookies`] without a cookie.
    NoCookies,
    TooMany {
        what: &'static str,
        max: usize,
    },
    /// `max` is in bytes.
    TooLong {
        what: &'static str,
        max: usize,
    },
    /// The request as a whole is larger than a message may be.
    TooLarge,
    /// Empty, or with characters that have no place in it.
    Invalid {
        what: &'static str,
    },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLinks => f.write_str("there is no link in the request"),
            Self::NoCookies => f.write_str("there is no cookie in the request"),
            Self::TooMany { what, max } => write!(f, "more than {max} {what}"),
            Self::TooLong { what, max } => write!(f, "{what} is longer than {max} bytes"),
            Self::TooLarge => f.write_str("the request is too large"),
            Self::Invalid { what } => write!(f, "{what} is not valid"),
        }
    }
}

impl Error for Problem {}

#[cfg(test)]
mod tests {
    use super::*;

    fn full() -> Link {
        Link {
            url: "https://user:hunter2@files.example/v.mp4?sig=s3cr3t".into(),
            kind: Some(LinkKind::Caught),
            page_url: Some("https://user:hunter2@page.example/watch?sig=s3cr3t".into()),
            page_title: Some("A title s3cr3t".into()),
            headers: vec![
                Header::new("Cookie", "session=s3cr3t"),
                Header::new("Cookie: s3cr3t", ""),
            ],
            file_name: Some("s3cr3t.mp4".into()),
        }
    }

    fn add(change: impl FnOnce(&mut Link)) -> Result<(), Problem> {
        let mut link = Link::new("https://example.com/f");
        change(&mut link);
        Request::Add { links: vec![link] }.check()
    }

    #[test]
    fn debug_output_has_no_secrets() {
        let request = Request::Add {
            links: vec![full()],
        };
        for text in [format!("{request:?}"), format!("{request:#?}")] {
            for secret in ["s3cr3t", "hunter2", "user", "sig"] {
                assert!(!text.contains(secret), "{secret} is in {text}");
            }
            assert!(text.contains("https://files.example/…"), "{text}");
            assert!(text.contains("Cookie: …"), "{text}");
        }
    }

    #[test]
    fn a_request_survives_the_trip() {
        for request in [
            Request::Show,
            Request::Ping,
            Request::Add {
                links: vec![full(), Link::new("magnet:?xt=urn:btih:a")],
            },
        ] {
            let json = serde_json::to_string(&request).unwrap();
            assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), request);
        }
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let json =
            r#"{"request":"add","later":1,"links":[{"url":"https://a.example","later":{}}]}"#;
        assert_eq!(
            serde_json::from_str::<Request>(json).unwrap(),
            Request::add(["https://a.example"])
        );
    }

    #[test]
    fn a_kind_is_one_of_three_words() {
        for (word, kind) in [
            ("caught", LinkKind::Caught),
            ("chosen", LinkKind::Chosen),
            ("download", LinkKind::Download),
        ] {
            let json = format!(r#"{{"url":"a","kind":"{word}"}}"#);
            let link: Link = serde_json::from_str(&json).unwrap();
            assert_eq!(link.kind, Some(kind));
            assert_eq!(serde_json::to_string(&link).unwrap(), json);
        }
    }

    #[test]
    fn a_kind_that_nobody_knows_does_not_cost_the_link() {
        for kind in ["null", r#""dreamt""#, "7", r#"["caught"]"#, r#"{"a":[1]}"#] {
            let json = format!(
                r#"{{"request":"add","links":[{{"url":"a","kind":{kind}}},{{"url":"b"}}]}}"#
            );
            let request: Request = serde_json::from_str(&json).unwrap();
            assert_eq!(request, Request::add(["a", "b"]), "{kind}");
        }
    }

    /// A link as builds had it that knew of no kinds.
    #[test]
    fn an_older_build_reads_a_link_with_a_kind() {
        #[derive(Deserialize)]
        #[serde(tag = "request", rename_all = "snake_case")]
        enum Older {
            Add { links: Vec<OlderLink> },
        }
        #[derive(Debug, PartialEq, Deserialize)]
        struct OlderLink {
            url: String,
            #[serde(default)]
            page_title: Option<String>,
        }
        let links = vec![full()];
        let json = serde_json::to_string(&Request::Add { links }).unwrap();
        assert!(json.contains(r#""kind":"caught""#));
        let Older::Add { links } = serde_json::from_str(&json).unwrap();
        let expected = OlderLink {
            url: full().url,
            page_title: full().page_title,
        };
        assert_eq!(links, [expected]);
    }

    #[test]
    fn limits_hold_for_every_text() {
        assert_eq!(Request::add([""; 0]).check(), Err(Problem::NoLinks));
        assert!(Request::add(["a"; MAX_LINKS]).check().is_ok());
        assert!(Request::add(["a"; MAX_LINKS + 1]).check().is_err());

        type Set = fn(&mut Link, String);
        let texts: [(usize, Set); 6] = [
            (MAX_URL, |l, t| l.url = t),
            (MAX_URL, |l, t| l.page_url = Some(t)),
            (MAX_TITLE, |l, t| l.page_title = Some(t)),
            (MAX_FILE_NAME, |l, t| l.file_name = Some(t)),
            (MAX_HEADER_NAME, |l, t| l.headers = vec![Header::new(t, "")]),
            (MAX_HEADER_VALUE, |l, t| {
                l.headers = vec![Header::new("a", t)]
            }),
        ];
        for (index, (max, set)) in texts.into_iter().enumerate() {
            assert_eq!(add(|l| set(l, "a".repeat(max))), Ok(()), "text {index}");
            let long = add(|l| set(l, "a".repeat(max + 1)));
            assert!(
                matches!(long, Err(Problem::TooLong { .. })),
                "text {index}: {long:?}"
            );
        }

        let headers = |n| vec![Header::new("a", "b"); n];
        assert_eq!(add(|l| l.headers = headers(MAX_HEADERS)), Ok(()));
        assert!(add(|l| l.headers = headers(MAX_HEADERS + 1)).is_err());
    }

    #[test]
    fn texts_that_break_out_are_refused() {
        let invalid = |change: fn(&mut Link)| {
            assert!(matches!(add(change), Err(Problem::Invalid { .. })));
        };
        invalid(|l| l.url = " ".into());
        invalid(|l| l.url = "https://a.example/\nb".into());
        invalid(|l| l.page_url = Some("a\0".into()));
        invalid(|l| l.page_title = Some("a\0".into()));
        invalid(|l| l.file_name = Some("a\u{1b}[2J".into()));
        invalid(|l| l.headers = vec![Header::new("", "a")]);
        invalid(|l| l.headers = vec![Header::new("a b", "a")]);
        invalid(|l| l.headers = vec![Header::new("a", "b\r\nc: d")]);
        assert_eq!(add(|l| l.page_title = Some("a\n\tb".into())), Ok(()));
    }

    #[test]
    fn a_bad_link_costs_the_others_nothing() {
        let good = |n| full_of(&format!("https://{n}.example/v"));
        let mut bad_header = full_of("https://s3cr3t.example/v");
        bad_header.headers = vec![Header::new("Cookie", "s3cr3t\r\nb: c")];
        let links = vec![
            full_of("https://s3cr3t.example/\nv"),
            good("a"),
            full_of(&"s3cr3t".repeat(MAX_URL)),
            bad_header,
            good("b"),
        ];
        let request = Request::Add { links };
        assert_eq!(request.check(), Ok(()));
        let (request, left_out) = request.sorted().unwrap();
        let links = vec![good("a"), good("b")];
        assert_eq!(request, Request::Add { links });
        let said: Vec<_> = left_out
            .iter()
            .map(|left| (left.number, left.message.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                (1, "a link is not valid"),
                (3, "a link is longer than 16384 bytes"),
                (4, "a header value is not valid"),
            ]
        );

        // Without a good one there is nothing to take.
        let request = Request::add(["a\nb", ""]);
        let problem = Problem::Invalid { what: "a link" };
        assert_eq!(request.check(), Err(problem));
        assert_eq!(request.sorted(), Err(problem));
        // The number of links is a limit of the whole.
        assert!(Request::add(["a"; MAX_LINKS + 1]).sorted().is_err());
        assert_eq!(Request::Show.sorted(), Ok((Request::Show, Vec::new())));
    }

    fn full_of(url: &str) -> Link {
        Link {
            headers: vec![Header::new("Cookie", "session=s3cr3t")],
            ..Link::new(url)
        }
    }
}
