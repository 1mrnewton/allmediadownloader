//! Magnet links (BEP 9): a torrent named by its info-hash, with hints on
//! where to find it.
//!
//! ```
//! use allmedia_torrent::magnet::Magnet;
//!
//! let magnet: Magnet = "magnet:?xt=urn:btih:a9993e364706816aba3e25717850c26c9cd0d89d\
//!     &dn=Some+file.iso&tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce"
//!     .parse()
//!     .unwrap();
//! assert_eq!(magnet.info_hash().to_string(), "a9993e364706816aba3e25717850c26c9cd0d89d");
//! assert_eq!(magnet.name(), Some("Some file.iso"));
//! assert_eq!(magnet.trackers(), ["udp://tracker.example:6969/announce"]);
//!
//! // Printing gives a link that parses to the same value.
//! assert_eq!(magnet.to_string().parse::<Magnet>().unwrap(), magnet);
//! ```
//!
//! # What is read
//!
//! | Parameter | Meaning |
//! |---|---|
//! | `xt=urn:btih:` | The info-hash: 40 hex digits, or 32 base32 characters in older links |
//! | `dn` | A name to show until the real one is known |
//! | `xl` | The size in bytes |
//! | `tr` | A tracker; may be repeated |
//! | `ws` | A web seed (BEP 19); may be repeated |
//! | `x.pe` | A peer to try, as `host:port`; may be repeated |
//!
//! Values are percent-decoded; in `dn` a `+` is also a space, as many sites
//! write it. `tr.1`, `tr.2` and the like are read as `tr`. Parameters this
//! crate does not know are kept, in order, and printed again. A `dn` or `xl`
//! given twice counts once, the first time, and a `tr`, `ws` or `x.pe` with
//! nothing in it is dropped.
//!
//! A link naming only a version 2 hash (`xt=urn:btmh:`) is
//! [`Unsupported`]. A hybrid link names both hashes and is read by its
//! version 1 hash; the other one is kept with the unknown parameters.

pub(crate) mod percent;

use std::fmt;
use std::str::FromStr;

use crate::metainfo::Unsupported;
use crate::{InfoHash, ParseInfoHashError};

/// A magnet link.
///
/// Parse one with [`str::parse`] or [`Magnet::parse`], make one with
/// [`Magnet::new`], print one with `to_string()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Magnet {
    info_hash: InfoHash,
    name: Option<String>,
    length: Option<u64>,
    trackers: Vec<String>,
    web_seeds: Vec<String>,
    peers: Vec<String>,
    other: Vec<(String, String)>,
}

impl Magnet {
    /// A link that names a torrent and says nothing more.
    pub fn new(info_hash: InfoHash) -> Self {
        Self {
            info_hash,
            name: None,
            length: None,
            trackers: Vec::new(),
            web_seeds: Vec::new(),
            peers: Vec::new(),
            other: Vec::new(),
        }
    }

    /// Reads a magnet link. Spaces around it are ignored.
    pub fn parse(link: &str) -> Result<Self, Error> {
        let link = link.trim();
        let query = link
            .get(..SCHEME.len())
            .filter(|scheme| scheme.eq_ignore_ascii_case(SCHEME))
            .and_then(|_| link[SCHEME.len()..].strip_prefix('?'))
            .ok_or(Error::NotMagnet)?;

        let mut info_hash = None;
        let mut bad_hash = None;
        let mut version_2 = false;
        let mut magnet = Self::new(InfoHash::new([0; InfoHash::LEN]));

        for parameter in query.split('&') {
            let (key, value) = parameter.split_once('=').unwrap_or((parameter, ""));
            let key = percent::decode(key, false);
            match Key::of(&key) {
                Some(Key::Topic) => {
                    let topic = percent::decode(value, false);
                    match Topic::of(&topic) {
                        Topic::V1(Ok(hash)) if info_hash.is_none() => {
                            info_hash = Some(hash);
                            continue;
                        }
                        Topic::V1(Ok(_)) | Topic::Other => {}
                        Topic::V1(Err(error)) => {
                            bad_hash.get_or_insert(error);
                        }
                        Topic::V2 => version_2 = true,
                    }
                    magnet.other.push(("xt".to_owned(), topic));
                }
                Some(Key::Name) => {
                    let name = percent::decode(value, true);
                    if magnet.name.is_none() && !name.is_empty() {
                        magnet.name = Some(name);
                    }
                }
                Some(Key::Length) => {
                    if magnet.length.is_none() {
                        magnet.length = percent::decode(value, false).trim().parse().ok();
                    }
                }
                Some(Key::Tracker) => push(&mut magnet.trackers, &percent::decode(value, false)),
                Some(Key::WebSeed) => push(&mut magnet.web_seeds, &percent::decode(value, false)),
                Some(Key::Peer) => push(&mut magnet.peers, &percent::decode(value, false)),
                None if key.is_empty() => {}
                None => magnet.other.push((key, percent::decode(value, false))),
            }
        }

        magnet.info_hash = match (info_hash, bad_hash) {
            (Some(hash), _) => hash,
            (None, Some(error)) => return Err(Error::InvalidInfoHash(error)),
            (None, None) if version_2 => return Err(Error::Unsupported(Unsupported::V2Only)),
            (None, None) => return Err(Error::MissingInfoHash),
        };
        Ok(magnet)
    }

    /// The torrent the link names.
    pub fn info_hash(&self) -> InfoHash {
        self.info_hash
    }

    /// `dn`: a name to show until the torrent's own name is known.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// `xl`: the size of the torrent in bytes, if the link says.
    pub fn length(&self) -> Option<u64> {
        self.length
    }

    /// `tr`: trackers, in the order the link has them.
    pub fn trackers(&self) -> &[String] {
        &self.trackers
    }

    /// `ws`: web seeds, in the order the link has them.
    pub fn web_seeds(&self) -> &[String] {
        &self.web_seeds
    }

    /// `x.pe`: peers to try first, each as `host:port`, not checked further.
    pub fn peers(&self) -> &[String] {
        &self.peers
    }

    /// Parameters this crate does not use, as key and value, percent-decoded
    /// and in the order the link has them. Further `xt` topics are here too.
    pub fn other_parameters(&self) -> &[(String, String)] {
        &self.other
    }

    /// Sets the name. An empty name is no name.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        self.name = (!name.is_empty()).then_some(name);
        self
    }

    /// Sets the size in bytes.
    pub fn with_length(mut self, length: u64) -> Self {
        self.length = Some(length);
        self
    }

    /// Adds a tracker. Spaces around it are dropped, and so is a blank one.
    pub fn with_tracker(mut self, url: &str) -> Self {
        push(&mut self.trackers, url);
        self
    }

    /// Adds a web seed. Spaces around it are dropped, and so is a blank one.
    pub fn with_web_seed(mut self, url: &str) -> Self {
        push(&mut self.web_seeds, url);
        self
    }

    /// Adds a peer as `host:port`. Spaces around it are dropped, and so is a
    /// blank one.
    pub fn with_peer(mut self, address: &str) -> Self {
        push(&mut self.peers, address);
        self
    }
}

const SCHEME: &str = "magnet:";

/// Adds `value` without the spaces around it, unless nothing is left.
fn push(list: &mut Vec<String>, value: &str) {
    let value = value.trim();
    if !value.is_empty() {
        list.push(value.to_owned());
    }
}

/// The parameters with a meaning here.
enum Key {
    Topic,
    Name,
    Length,
    Tracker,
    WebSeed,
    Peer,
}

impl Key {
    /// Reads a parameter name, in any letter case. `tr.1`, `tr.2` ... are the
    /// numbered way to repeat a parameter and mean the same as `tr`.
    fn of(key: &str) -> Option<Self> {
        let key = key.to_ascii_lowercase();
        if key == "x.pe" {
            return Some(Self::Peer);
        }
        let base = match key.split_once('.') {
            None => key.as_str(),
            Some((base, number))
                if !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                base
            }
            Some(_) => return None,
        };
        match base {
            "xt" => Some(Self::Topic),
            "dn" => Some(Self::Name),
            "xl" => Some(Self::Length),
            "tr" => Some(Self::Tracker),
            "ws" => Some(Self::WebSeed),
            _ => None,
        }
    }
}

/// What an `xt` value names.
enum Topic {
    /// `urn:btih:`, a version 1 info-hash, readable or not.
    V1(Result<InfoHash, ParseInfoHashError>),
    /// `urn:btmh:`, a version 2 info-hash.
    V2,
    /// Something from another network.
    Other,
}

impl Topic {
    fn of(topic: &str) -> Self {
        const V1: &str = "urn:btih:";
        const V2: &str = "urn:btmh:";
        let has_prefix = |prefix: &str| {
            topic
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        };
        if has_prefix(V1) {
            Self::V1(topic[V1.len()..].parse())
        } else if has_prefix(V2) {
            Self::V2
        } else {
            Self::Other
        }
    }
}

impl fmt::Display for Magnet {
    /// The link: the info-hash in hex, then name, size, trackers, web seeds,
    /// peers and the parameters that were kept, each percent-encoded.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SCHEME}?xt=urn:btih:{}", self.info_hash)?;
        if let Some(name) = &self.name {
            f.write_str("&dn=")?;
            percent::encode(f, name, b"")?;
        }
        if let Some(length) = self.length {
            write!(f, "&xl={length}")?;
        }
        for tracker in &self.trackers {
            f.write_str("&tr=")?;
            percent::encode(f, tracker, b"")?;
        }
        for web_seed in &self.web_seeds {
            f.write_str("&ws=")?;
            percent::encode(f, web_seed, b"")?;
        }
        for peer in &self.peers {
            // Addresses stay readable: "host:port", "[::1]:6881".
            f.write_str("&x.pe=")?;
            percent::encode(f, peer, b":[]")?;
        }
        for (key, value) in &self.other {
            f.write_str("&")?;
            percent::encode(f, key, b"")?;
            f.write_str("=")?;
            // Colons stay, so "urn:btmh:..." is still that to other readers.
            percent::encode(f, value, b":")?;
        }
        Ok(())
    }
}

impl FromStr for Magnet {
    type Err = Error;

    fn from_str(link: &str) -> Result<Self, Self::Err> {
        Self::parse(link)
    }
}

/// Why a string is not a magnet link this crate can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// It does not start with `magnet:?`.
    NotMagnet,
    /// It has no `xt=urn:btih:` parameter, so it names no torrent.
    MissingInfoHash,
    /// Its `xt=urn:btih:` value is not an info-hash.
    InvalidInfoHash(ParseInfoHashError),
    /// A valid link of a kind this crate does not read.
    Unsupported(Unsupported),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotMagnet => {
                f.write_str("not a magnet link: it does not start with \"magnet:?\"")
            }
            Self::MissingInfoHash => {
                f.write_str("the magnet link names no torrent: it has no \"xt=urn:btih:\"")
            }
            Self::InvalidInfoHash(error) => write!(f, "the magnet link is damaged: {error}"),
            Self::Unsupported(what) => write!(f, "magnet link: {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidInfoHash(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SHA-1 of "abc", in the two encodings a link may use.
    const HEX: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
    const BASE32: &str = "VGMT4NSHA2AWVOR6EVYXQUGCNSONBWE5";

    fn hash() -> InfoHash {
        InfoHash::of(b"abc")
    }

    fn parse(link: &str) -> Magnet {
        Magnet::parse(link).unwrap()
    }

    #[test]
    fn the_smallest_link() {
        let magnet = parse(&format!("magnet:?xt=urn:btih:{HEX}"));
        assert_eq!(magnet, Magnet::new(hash()));
        assert_eq!(magnet.info_hash(), hash());
        assert_eq!(magnet.name(), None);
        assert_eq!(magnet.length(), None);
        assert!(magnet.trackers().is_empty());
        assert!(magnet.web_seeds().is_empty());
        assert!(magnet.peers().is_empty());
        assert!(magnet.other_parameters().is_empty());
    }

    #[test]
    fn hex_and_base32_name_the_same_torrent() {
        let hex = parse(&format!("magnet:?xt=urn:btih:{HEX}"));
        let base32 = parse(&format!("magnet:?xt=urn:btih:{BASE32}"));
        assert_eq!(hex.info_hash(), hash());
        assert_eq!(base32.info_hash(), hash());
        assert_eq!(hex, base32);
        // Either letter case, for both.
        let upper = parse(&format!("magnet:?xt=urn:btih:{}", HEX.to_uppercase()));
        let lower = parse(&format!("magnet:?xt=urn:btih:{}", BASE32.to_lowercase()));
        assert_eq!(upper, hex);
        assert_eq!(lower, hex);
    }

    #[test]
    fn name_trackers_web_seeds_and_length_are_percent_decoded() {
        let magnet = parse(&format!(
            "magnet:?xt=urn:btih:{HEX}\
             &dn=Caf%C3%A9%20%26%20bar.iso\
             &xl=1048576\
             &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce\
             &tr=https%3a%2f%2Fother.example%2Fannounce%3Fkey%3Da%26b%3D1\
             &ws=https%3A%2F%2Fmirror.example%2Fpub%2Fbar%20file.iso"
        ));
        assert_eq!(magnet.name(), Some("Café & bar.iso"));
        assert_eq!(magnet.length(), Some(1_048_576));
        assert_eq!(
            magnet.trackers(),
            [
                "udp://tracker.example:6969/announce",
                "https://other.example/announce?key=a&b=1"
            ]
        );
        assert_eq!(
            magnet.web_seeds(),
            ["https://mirror.example/pub/bar file.iso"]
        );
    }

    #[test]
    fn values_need_not_be_escaped() {
        let magnet = parse(&format!(
            "magnet:?xt=urn:btih:{HEX}&tr=udp://tracker.example:6969/announce&ws=http://m.example/f"
        ));
        assert_eq!(magnet.trackers(), ["udp://tracker.example:6969/announce"]);
        assert_eq!(magnet.web_seeds(), ["http://m.example/f"]);
    }

    #[test]
    fn a_plus_is_a_space_in_the_name_only() {
        let magnet = parse(&format!(
            "magnet:?xt=urn:btih:{HEX}&dn=Big+Buck+Bunny%2B&tr=http://t.example/a+b"
        ));
        assert_eq!(magnet.name(), Some("Big Buck Bunny+"));
        assert_eq!(magnet.trackers(), ["http://t.example/a+b"]);
    }

    #[test]
    fn peers_are_read() {
        let magnet = parse(&format!(
            "magnet:?xt=urn:btih:{HEX}&x.pe=198.51.100.7:6881&x.pe=%5B2001%3Adb8%3A%3A1%5D%3A51413"
        ));
        assert_eq!(magnet.peers(), ["198.51.100.7:6881", "[2001:db8::1]:51413"]);
    }

    #[test]
    fn parameters_may_come_in_any_order_and_letter_case() {
        let magnet = parse(&format!(
            "MAGNET:?TR=http://t.example/a&DN=name&XT=URN:BTIH:{HEX}&Ws=http://w.example/"
        ));
        assert_eq!(magnet.info_hash(), hash());
        assert_eq!(magnet.name(), Some("name"));
        assert_eq!(magnet.trackers(), ["http://t.example/a"]);
        assert_eq!(magnet.web_seeds(), ["http://w.example/"]);
    }

    #[test]
    fn numbered_parameters_are_read_like_plain_ones() {
        let magnet = parse(&format!(
            "magnet:?xt.1=urn:btih:{HEX}&tr.1=http://one.example/a&tr.2=http://two.example/a&ws.1=http://w.example/"
        ));
        assert_eq!(magnet.info_hash(), hash());
        assert_eq!(
            magnet.trackers(),
            ["http://one.example/a", "http://two.example/a"]
        );
        assert_eq!(magnet.web_seeds(), ["http://w.example/"]);
        assert!(magnet.other_parameters().is_empty());
    }

    #[test]
    fn unknown_parameters_are_kept_in_order() {
        let magnet = parse(&format!(
            "magnet:?so=0,2-4&xt=urn:btih:{HEX}&kt=key+words&flag&x.other=a%20b&tr.x=odd"
        ));
        assert_eq!(magnet.info_hash(), hash());
        let other: Vec<(&str, &str)> = magnet
            .other_parameters()
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            other,
            [
                ("so", "0,2-4"),
                ("kt", "key+words"),
                ("flag", ""),
                ("x.other", "a b"),
                ("tr.x", "odd")
            ]
        );
    }

    #[test]
    fn blank_values_and_stray_separators_are_skipped() {
        let magnet = parse(&format!(
            "  magnet:?&&xt=urn:btih:{HEX}&dn=&tr=&tr=%20&ws=&x.pe=&=orphan&xl=&  "
        ));
        assert_eq!(magnet.name(), None);
        assert_eq!(magnet.length(), None);
        assert!(magnet.trackers().is_empty());
        assert!(magnet.web_seeds().is_empty());
        assert!(magnet.peers().is_empty());
        assert!(magnet.other_parameters().is_empty());
        assert_eq!(magnet, Magnet::new(hash()));
    }

    #[test]
    fn the_first_name_and_length_win() {
        let magnet = parse(&format!(
            "magnet:?xt=urn:btih:{HEX}&dn=first&dn=second&xl=10&xl=20"
        ));
        assert_eq!(magnet.name(), Some("first"));
        assert_eq!(magnet.length(), Some(10));
    }

    #[test]
    fn a_length_that_is_not_a_number_is_ignored() {
        for bad in ["abc", "-5", "1.5", "99999999999999999999999"] {
            let magnet = parse(&format!("magnet:?xt=urn:btih:{HEX}&xl={bad}"));
            assert_eq!(magnet.length(), None, "{bad}");
        }
    }

    #[test]
    fn a_version_2_only_link_is_unsupported() {
        let link = "magnet:?xt=urn:btmh:1220caf1e1c30e81cb361b9ee167c4aa64228a7fa4fa9f6105232b28ad099f3a302e&dn=v2";
        assert_eq!(
            Magnet::parse(link),
            Err(Error::Unsupported(Unsupported::V2Only))
        );
    }

    #[test]
    fn a_hybrid_link_is_read_by_its_version_1_hash() {
        let v2 = "urn:btmh:1220caf1e1c30e81cb361b9ee167c4aa64228a7fa4fa9f6105232b28ad099f3a302e";
        for link in [
            format!("magnet:?xt=urn:btih:{HEX}&xt={v2}"),
            format!("magnet:?xt={v2}&xt=urn:btih:{HEX}"),
        ] {
            let magnet = parse(&link);
            assert_eq!(magnet.info_hash(), hash());
            assert_eq!(
                magnet.other_parameters(),
                [("xt".to_owned(), v2.to_owned())]
            );
            // The version 2 hash is printed again, readable to others.
            assert!(magnet.to_string().ends_with(&format!("&xt={v2}")));
        }
    }

    #[test]
    fn topics_of_other_networks_are_not_a_torrent() {
        let link = "magnet:?xt=urn:sha1:VGMT4NSHA2AWVOR6EVYXQUGCNSONBWE5&dn=x";
        assert_eq!(Magnet::parse(link), Err(Error::MissingInfoHash));
        assert_eq!(Magnet::parse("magnet:?dn=x"), Err(Error::MissingInfoHash));
        assert_eq!(Magnet::parse("magnet:?"), Err(Error::MissingInfoHash));
        // Beside a torrent hash they are kept.
        let magnet = parse(&format!("magnet:?xt=urn:sha1:ABC&xt=urn:btih:{HEX}"));
        assert_eq!(magnet.info_hash(), hash());
        assert_eq!(
            magnet.other_parameters(),
            [("xt".to_owned(), "urn:sha1:ABC".to_owned())]
        );
    }

    #[test]
    fn a_damaged_info_hash_is_an_error() {
        for bad in [
            "",
            "abc",
            &HEX[..39],
            &format!("{HEX}0"),
            &format!("{}g", &HEX[..39]),
        ] {
            let result = Magnet::parse(&format!("magnet:?xt=urn:btih:{bad}"));
            assert!(
                matches!(result, Err(Error::InvalidInfoHash(_))),
                "{bad:?}: {result:?}"
            );
        }
        // Unless another topic of the link can be read.
        let magnet = parse(&format!("magnet:?xt=urn:btih:abc&xt=urn:btih:{HEX}"));
        assert_eq!(magnet.info_hash(), hash());
    }

    #[test]
    fn the_first_readable_info_hash_wins() {
        let second = InfoHash::of(b"second");
        let magnet = parse(&format!("magnet:?xt=urn:btih:{HEX}&xt=urn:btih:{second}"));
        assert_eq!(magnet.info_hash(), hash());
        assert_eq!(
            magnet.other_parameters(),
            [("xt".to_owned(), format!("urn:btih:{second}"))]
        );
    }

    #[test]
    fn other_things_are_not_magnet_links() {
        for not in [
            "",
            "magnet",
            "magnet:",
            "magnet:xt=urn:btih:abc",
            "http://example.com/?xt=urn:btih:abc",
            "xt=urn:btih:abc",
            "mágnet:?x",
            "magne\u{2764}:?",
        ] {
            assert_eq!(Magnet::parse(not), Err(Error::NotMagnet), "{not:?}");
        }
    }

    #[test]
    fn a_link_is_printed_with_its_parts_in_a_fixed_order() {
        let magnet = Magnet::new(hash())
            .with_tracker("udp://tracker.example:6969/announce")
            .with_web_seed("https://mirror.example/pub/")
            .with_peer("[2001:db8::1]:51413")
            .with_length(42)
            .with_name("Café & bar+.iso");
        assert_eq!(
            magnet.to_string(),
            format!(
                "magnet:?xt=urn:btih:{HEX}\
                 &dn=Caf%C3%A9%20%26%20bar%2B.iso\
                 &xl=42\
                 &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce\
                 &ws=https%3A%2F%2Fmirror.example%2Fpub%2F\
                 &x.pe=[2001:db8::1]:51413"
            )
        );
        assert_eq!(
            Magnet::new(hash()).to_string(),
            format!("magnet:?xt=urn:btih:{HEX}")
        );
    }

    #[test]
    fn printing_then_parsing_gives_the_same_link() {
        let built = Magnet::new(hash())
            .with_name("a name with spaces, a+plus, 100% & more = fun? #1 文件")
            .with_length(u64::MAX)
            .with_tracker("udp://tracker.example:6969/announce")
            .with_tracker("https://other.example/announce?key=a&b=1+2")
            .with_web_seed("https://mirror.example/pub/a b/")
            .with_peer("198.51.100.7:6881")
            .with_peer("[2001:db8::1]:51413");
        assert_eq!(parse(&built.to_string()), built);

        // Also for a link that came in with parameters of its own.
        let parsed = parse(&format!(
            "magnet:?so=0,2-4&xt=urn:btmh:1220ab&tr.1=http://t.example/a&xt=urn:btih:{BASE32}\
             &dn=x+y&flag&odd%3Dkey=odd%26value&xt=urn:btih:broken"
        ));
        assert_eq!(parsed.other_parameters().len(), 5);
        assert_eq!(parse(&parsed.to_string()), parsed);
    }

    #[test]
    fn the_builder_drops_blank_values() {
        let magnet = Magnet::new(hash())
            .with_name("")
            .with_tracker("")
            .with_tracker("  ")
            .with_web_seed("")
            .with_peer(" ")
            .with_tracker(" http://t.example/a ");
        assert_eq!(magnet.name(), None);
        assert_eq!(magnet.trackers(), ["http://t.example/a"]);
        assert!(magnet.web_seeds().is_empty());
        assert!(magnet.peers().is_empty());
        assert_eq!(parse(&magnet.to_string()), magnet);
    }

    #[test]
    fn error_messages_say_what_is_wrong() {
        assert!(Error::NotMagnet.to_string().contains("magnet:?"));
        assert!(Error::MissingInfoHash.to_string().contains("xt=urn:btih:"));
        let error = Magnet::parse("magnet:?xt=urn:btih:abc").unwrap_err();
        assert!(error.to_string().contains("40 hex or 32 base32"));
        assert!(std::error::Error::source(&error).is_some());
        let error = Magnet::parse("magnet:?xt=urn:btmh:1220").unwrap_err();
        assert!(error.to_string().contains("version 2"));
    }
}
