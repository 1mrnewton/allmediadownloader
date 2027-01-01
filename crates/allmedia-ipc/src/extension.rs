//! The browser extension, as it names itself beside a request.

use serde::{Deserialize, Serialize};

use crate::{Request, frame, request::if_known};

/// The longest version of an extension.
pub const MAX_VERSION: usize = 32;

/// The browsers that the extension can tell apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Browser {
    Chrome,
    Edge,
    Chromium,
    Firefox,
    /// Any other, such as one made from Chromium under a name of its own.
    Other,
}

impl Browser {
    pub const ALL: [Self; 5] = [
        Self::Chrome,
        Self::Edge,
        Self::Chromium,
        Self::Firefox,
        Self::Other,
    ];

    /// The word for it in messages.
    pub fn name(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Edge => "edge",
            Self::Chromium => "chromium",
            Self::Firefox => "firefox",
            Self::Other => "other",
        }
    }

    /// The browser with this [`Browser::name`].
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|browser| browser.name() == name)
    }
}

/// The extension that sent a request: the browser it runs in, and its own
/// version, which not every one says. That for Firefox keeps it to itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Sent")]
pub struct Extension {
    browser: Browser,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

impl Extension {
    /// `None` if `version` is not what a manifest can have: digits and dots,
    /// at most [`MAX_VERSION`] of them.
    pub fn new(browser: Browser, version: impl Into<String>) -> Option<Self> {
        let version = version.into();
        let fits = (1..=MAX_VERSION).contains(&version.len())
            && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        let version = Some(version);
        fits.then_some(Self { browser, version })
    }

    /// One whose version is not known.
    pub fn without_version(browser: Browser) -> Self {
        let version = None;
        Self { browser, version }
    }

    pub fn browser(&self) -> Browser {
        self.browser
    }

    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }
}

/// An [`Extension`] that nobody has checked.
#[derive(Deserialize)]
struct Sent {
    browser: Browser,
    version: Option<String>,
}

impl TryFrom<Sent> for Extension {
    type Error = &'static str;

    fn try_from(sent: Sent) -> Result<Self, Self::Error> {
        let Some(version) = sent.version else {
            return Ok(Self::without_version(sent.browser));
        };
        Self::new(sent.browser, version).ok_or("the version is not valid")
    }
}

/// A request as it goes over the stream, with who sends it beside it.
#[derive(Serialize)]
pub(crate) struct Signed<'a> {
    #[serde(flatten)]
    pub(crate) request: &'a Request,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) from: Option<&'a Extension>,
}

/// Who sent the message, if it says so in a way that is understood. It is
/// read apart from the request, so that it can never cost it.
pub(crate) fn sender(body: &[u8]) -> Option<Extension> {
    #[derive(Deserialize)]
    struct Signature {
        #[serde(default, deserialize_with = "if_known")]
        from: Option<Extension>,
    }
    frame::decode::<Signature>(body).ok()?.from
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge() -> Extension {
        Extension::new(Browser::Edge, "0.1.0").unwrap()
    }

    #[test]
    fn a_browser_has_one_word_everywhere() {
        for browser in Browser::ALL {
            let word = format!("{:?}", browser.name());
            assert_eq!(serde_json::to_string(&browser).unwrap(), word);
            assert_eq!(Browser::named(browser.name()), Some(browser));
        }
        assert_eq!(Browser::named("Chrome"), None);
    }

    #[test]
    fn a_version_is_digits_and_dots() {
        let is_one = |version: &str| Extension::new(Browser::Chrome, version).is_some();
        let longest = "1".repeat(MAX_VERSION);
        for version in ["1", "0.1.0", "3.1.2.4567", &longest] {
            assert!(is_one(version), "{version}");
        }
        let too_long = "1".repeat(MAX_VERSION + 1);
        for version in ["", "1.0b1", "1 0", "v1", "1.0\n", "١", &too_long] {
            assert!(!is_one(version), "{version}");
        }
    }

    #[test]
    fn a_request_goes_out_with_its_sender_beside_it() {
        let write = |request: &Request, from: Option<&Extension>| {
            serde_json::to_string(&Signed { request, from }).unwrap()
        };
        let from = r#""from":{"browser":"edge","version":"0.1.0"}"#;
        for (request, plain) in [
            (Request::Ping, r#"{"request":"ping"}"#),
            (Request::Show, r#"{"request":"show"}"#),
            (
                Request::add(["a"]),
                r#"{"request":"add","links":[{"url":"a"}]}"#,
            ),
        ] {
            // Without a sender it is what it always was.
            assert_eq!(write(&request, None), plain);
            let signed = write(&request, Some(&edge()));
            assert_eq!(
                signed,
                format!("{},{from}}}", plain.strip_suffix('}').unwrap())
            );
            assert_eq!(sender(signed.as_bytes()), Some(edge()));
            assert_eq!(serde_json::from_str::<Request>(&signed).unwrap(), request);
        }
    }

    #[test]
    fn a_sender_may_keep_its_version_to_itself() {
        let firefox = Extension::without_version(Browser::Firefox);
        assert_eq!(firefox.version(), None);
        let request = &Request::Ping;
        let from = Some(&firefox);
        let signed = serde_json::to_string(&Signed { request, from }).unwrap();
        assert_eq!(signed, r#"{"request":"ping","from":{"browser":"firefox"}}"#);
        assert_eq!(sender(signed.as_bytes()), Some(firefox));
    }

    #[test]
    fn a_sender_that_nobody_understands_is_nobody() {
        let long = format!(r#"{{"browser":"edge","version":"{}"}}"#, "1".repeat(99));
        for from in [
            "null",
            "7",
            r#""edge""#,
            r#"["edge"]"#,
            "{}",
            r#"{"version":"1"}"#,
            r#"{"browser":"mosaic"}"#,
            r#"{"browser":"mosaic","version":"1"}"#,
            r#"{"browser":"edge","version":1}"#,
            r#"{"browser":"edge","version":"beta"}"#,
            &long,
        ] {
            let json = format!(r#"{{"request":"add","links":[{{"url":"a"}}],"from":{from}}}"#);
            assert_eq!(sender(json.as_bytes()), None, "{from}");
            let request: Request = serde_json::from_str(&json).unwrap();
            assert_eq!(request, Request::add(["a"]), "{from}");
        }
    }
}
