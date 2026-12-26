//! The whole `.torrent` file: the info dictionary and what stands around it.

use std::collections::HashSet;

use super::error::Error;
use super::info::Info;
use crate::InfoHash;
use crate::bencode::{self, Dict, Item, Value};
use crate::magnet::Magnet;

/// A `.torrent` file.
///
/// ```
/// use allmedia_torrent::metainfo::Metainfo;
///
/// let bytes = b"d8:announce20:http://t.example/ann4:infod6:lengthi5e4:name5:a.txt\
///     12:piece lengthi16384e6:pieces20:01234567890123456789ee";
/// let torrent = Metainfo::from_bytes(bytes).unwrap();
/// assert_eq!(torrent.info().name(), "a.txt");
/// assert_eq!(torrent.info().total_length(), 5);
/// assert_eq!(torrent.announce(), Some("http://t.example/ann"));
/// assert_eq!(torrent.info_hash().to_string().len(), 40);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metainfo {
    info: Info,
    announce: Option<String>,
    announce_list: Vec<Vec<String>>,
    web_seeds: Vec<String>,
    creation_date: Option<i64>,
    comment: Option<String>,
    created_by: Option<String>,
}

impl Metainfo {
    /// Reads the bytes of a `.torrent` file.
    ///
    /// The `info` dictionary is read strictly: anything wrong in it is an
    /// error. The keys around it are hints, and files in the wild get them
    /// wrong in many small ways, so one that is absent or malformed is
    /// skipped and the rest is read.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let value = bencode::decode(bytes)?;
        let dict = value.as_dict().ok_or(Error::WrongType("torrent"))?;
        let info = Info::from_value(dict.get("info").ok_or(Error::Missing("info"))?)?;
        Ok(Self {
            info,
            announce: dict.get("announce").and_then(url),
            announce_list: dict.get("announce-list").map(tiers).unwrap_or_default(),
            web_seeds: dict.get("url-list").map(urls).unwrap_or_default(),
            creation_date: dict.get("creation date").and_then(Value::as_int),
            comment: text(dict, "comment", "comment.utf-8"),
            created_by: text(dict, "created by", "created by.utf-8"),
        })
    }

    /// The bytes of a `.torrent` file that says the same.
    ///
    /// The info dictionary is in it byte for byte, so the torrent stays the
    /// same one. Around it stands what this type knows of; other keys of a
    /// file that was read are not kept. With this the details that came from
    /// peers after a magnet link can be saved, and need not be fetched again.
    pub fn to_bytes(&self) -> Vec<u8> {
        let text = |text: &str| Item::from(text);
        let texts = |all: &[String]| Item::list(all.iter().map(|one| text(one)));
        let tiers = || Item::list(self.announce_list.iter().map(|tier| texts(tier)));
        // The keys have to be in order.
        let before = [
            ("announce", self.announce.as_deref().map(text)),
            (
                "announce-list",
                (!self.announce_list.is_empty()).then(tiers),
            ),
            ("comment", self.comment.as_deref().map(text)),
            ("created by", self.created_by.as_deref().map(text)),
            ("creation date", self.creation_date.map(Item::from)),
        ];
        let mut bytes = b"d".to_vec();
        for (key, value) in before {
            if let Some(value) = value {
                Item::from(key).encode_into(&mut bytes);
                value.encode_into(&mut bytes);
            }
        }
        Item::from("info").encode_into(&mut bytes);
        bytes.extend_from_slice(self.info.as_bytes());
        if !self.web_seeds.is_empty() {
            Item::from("url-list").encode_into(&mut bytes);
            texts(&self.web_seeds).encode_into(&mut bytes);
        }
        bytes.push(b'e');
        bytes
    }

    /// Joins the info dictionary that [`metadata::Fetch`] got from peers with
    /// the trackers and web seeds of the magnet link it was looked up for.
    /// `None` if the link names another torrent.
    ///
    /// A link does not say how its trackers belong together, so each becomes
    /// a tier of its own: they are asked in the order of the link.
    ///
    /// [`metadata::Fetch`]: crate::metadata::Fetch
    pub fn from_magnet(info: Info, magnet: &Magnet) -> Option<Self> {
        (info.info_hash() == magnet.info_hash()).then(|| Self {
            info,
            announce: None,
            announce_list: magnet
                .trackers()
                .iter()
                .map(|link| vec![link.clone()])
                .collect(),
            web_seeds: magnet.web_seeds().to_vec(),
            creation_date: None,
            comment: None,
            created_by: None,
        })
    }

    /// What the torrent contains.
    pub fn info(&self) -> &Info {
        &self.info
    }

    /// The identity of the torrent: SHA-1 of the `info` dictionary as it
    /// stood in the file.
    pub fn info_hash(&self) -> InfoHash {
        self.info.info_hash()
    }

    /// The tracker under `announce`.
    pub fn announce(&self) -> Option<&str> {
        self.announce.as_deref()
    }

    /// The trackers under `announce-list` (BEP 12), in tiers: a client tries
    /// the trackers of the first tier before any of the second, and so on.
    /// Empty if the torrent has no such list.
    pub fn announce_list(&self) -> &[Vec<String>] {
        &self.announce_list
    }

    /// The trackers to use, in tiers. By BEP 12 that is `announce-list` when
    /// it names any tracker, and otherwise `announce` as a tier of its own.
    /// Empty for a torrent without trackers.
    pub fn tracker_tiers(&self) -> Vec<Vec<&str>> {
        if self.announce_list.is_empty() {
            self.announce.iter().map(|url| vec![url.as_str()]).collect()
        } else {
            self.announce_list
                .iter()
                .map(|tier| tier.iter().map(String::as_str).collect())
                .collect()
        }
    }

    /// The web seeds under `url-list` (BEP 19): HTTP or FTP addresses the
    /// same data can be fetched from.
    pub fn web_seeds(&self) -> &[String] {
        &self.web_seeds
    }

    /// When the torrent was made, in seconds since the start of 1970 (UTC).
    pub fn creation_date(&self) -> Option<i64> {
        self.creation_date
    }

    /// A free-text note from whoever made the torrent.
    pub fn comment(&self) -> Option<&str> {
        self.comment.as_deref()
    }

    /// The program that made the torrent.
    pub fn created_by(&self) -> Option<&str> {
        self.created_by.as_deref()
    }

    /// A magnet link for this torrent: its info-hash, name and size, the
    /// trackers of every tier (each once, tiers in order) and the web seeds.
    pub fn magnet(&self) -> Magnet {
        let mut magnet = Magnet::new(self.info_hash())
            .with_name(self.info.name())
            .with_length(self.info.total_length());
        let mut seen = HashSet::new();
        for tracker in self.tracker_tiers().into_iter().flatten() {
            if seen.insert(tracker) {
                magnet = magnet.with_tracker(tracker);
            }
        }
        for web_seed in &self.web_seeds {
            magnet = magnet.with_web_seed(web_seed);
        }
        magnet
    }
}

/// A URL: a byte string that is UTF-8 and not blank. Spaces and line breaks
/// around it, which some files have, are dropped.
fn url(value: &Value<'_>) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// `url-list`: one URL, or a list of them.
fn urls(value: &Value<'_>) -> Vec<String> {
    match value.as_list() {
        Some(items) => items.iter().filter_map(url).collect(),
        None => url(value).into_iter().collect(),
    }
}

/// `announce-list`: a list of tiers, each a list of URLs. A URL standing
/// where a tier should be is taken as a tier of one. Tiers left with no URL
/// are dropped.
fn tiers(value: &Value<'_>) -> Vec<Vec<String>> {
    value
        .as_list()
        .unwrap_or_default()
        .iter()
        .map(urls)
        .filter(|tier| !tier.is_empty())
        .collect()
}

/// Optional text under `key`, or under `utf8_key` if that is there and is
/// UTF-8. Bytes that are not UTF-8 become U+FFFD.
fn text(dict: &Dict<'_>, key: &str, utf8_key: &str) -> Option<String> {
    if let Some(text) = dict.get(utf8_key).and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    let bytes = dict.get(key)?.as_bytes()?;
    Some(String::from_utf8_lossy(bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Item {
        Item::dict([
            ("name", Item::from("file.bin")),
            ("piece length", Item::from(4)),
            ("pieces", Item::from(vec![9; 60])),
            ("length", Item::from(10)),
        ])
    }

    /// A torrent with `extra` keys beside `info`.
    fn torrent(extra: Vec<(&'static str, Item)>) -> Metainfo {
        let mut entries = vec![("info", info())];
        entries.extend(extra);
        Metainfo::from_bytes(&Item::dict(entries).encode()).unwrap()
    }

    fn list(urls: &[&str]) -> Item {
        Item::list(urls.iter().map(|url| Item::from(*url)))
    }

    #[test]
    fn a_torrent_with_nothing_but_info() {
        let torrent = torrent(vec![]);
        assert_eq!(torrent.info().name(), "file.bin");
        assert_eq!(torrent.info_hash(), InfoHash::of(&info().encode()));
        assert_eq!(torrent.announce(), None);
        assert!(torrent.announce_list().is_empty());
        assert!(torrent.tracker_tiers().is_empty());
        assert!(torrent.web_seeds().is_empty());
        assert_eq!(torrent.creation_date(), None);
        assert_eq!(torrent.comment(), None);
        assert_eq!(torrent.created_by(), None);
    }

    #[test]
    fn the_top_level_must_be_a_dictionary_with_info() {
        assert_eq!(
            Metainfo::from_bytes(b"le"),
            Err(Error::WrongType("torrent"))
        );
        assert_eq!(Metainfo::from_bytes(b"de"), Err(Error::Missing("info")));
        assert_eq!(
            Metainfo::from_bytes(b"d4:info1:xe"),
            Err(Error::WrongType("info"))
        );
        assert!(matches!(Metainfo::from_bytes(b""), Err(Error::Bencode(_))));
        assert!(matches!(
            Metainfo::from_bytes(b"d4:infodeextra"),
            Err(Error::Bencode(_))
        ));
    }

    #[test]
    fn an_error_inside_info_is_reported() {
        let bytes = Item::dict([("info", Item::dict([("name", Item::from("x"))]))]).encode();
        assert_eq!(
            Metainfo::from_bytes(&bytes),
            Err(Error::Missing("piece length"))
        );
    }

    #[test]
    fn announce_alone_is_one_tier() {
        let torrent = torrent(vec![("announce", Item::from("http://t.example/a"))]);
        assert_eq!(torrent.announce(), Some("http://t.example/a"));
        assert!(torrent.announce_list().is_empty());
        assert_eq!(torrent.tracker_tiers(), [["http://t.example/a"]]);
    }

    #[test]
    fn announce_list_is_read_as_tiers_and_replaces_announce() {
        let tiers = Item::list([
            list(&["http://one.example/a", "udp://one.example:6969"]),
            list(&["http://backup.example/a"]),
        ]);
        let torrent = torrent(vec![
            ("announce", Item::from("http://old.example/a")),
            ("announce-list", tiers),
        ]);
        assert_eq!(torrent.announce(), Some("http://old.example/a"));
        assert_eq!(
            torrent.announce_list(),
            [
                vec!["http://one.example/a", "udp://one.example:6969"],
                vec!["http://backup.example/a"]
            ]
        );
        assert_eq!(
            torrent.tracker_tiers(),
            [
                vec!["http://one.example/a", "udp://one.example:6969"],
                vec!["http://backup.example/a"]
            ]
        );
    }

    #[test]
    fn an_announce_list_without_trackers_leaves_announce_in_use() {
        for empty in [Item::list([]), Item::list([list(&[])]), Item::from(3)] {
            let torrent = torrent(vec![
                ("announce", Item::from("http://t.example/a")),
                ("announce-list", empty),
            ]);
            assert!(torrent.announce_list().is_empty());
            assert_eq!(torrent.tracker_tiers(), [["http://t.example/a"]]);
        }
    }

    #[test]
    fn a_sloppy_announce_list_is_read_as_far_as_it_makes_sense() {
        let tiers = Item::list([
            // A URL where a tier should be.
            Item::from("http://flat.example/a"),
            // Blank and non-text entries inside a tier.
            Item::list([
                Item::from(""),
                Item::from("  http://padded.example/a\n"),
                Item::from(7),
                Item::from(&b"\xff\xfe"[..]),
            ]),
            // Nothing usable at all.
            Item::list([Item::from(" ")]),
            Item::from(1),
        ]);
        let torrent = torrent(vec![("announce-list", tiers)]);
        assert_eq!(
            torrent.announce_list(),
            [["http://flat.example/a"], ["http://padded.example/a"]]
        );
    }

    #[test]
    fn url_list_is_one_url_or_a_list() {
        let one = torrent(vec![("url-list", Item::from("http://mirror.example/f"))]);
        assert_eq!(one.web_seeds(), ["http://mirror.example/f"]);
        let many = torrent(vec![(
            "url-list",
            list(&["http://a.example/pub/", "", "ftp://b.example/pub/"]),
        )]);
        assert_eq!(
            many.web_seeds(),
            ["http://a.example/pub/", "ftp://b.example/pub/"]
        );
        assert!(
            torrent(vec![("url-list", Item::from(""))])
                .web_seeds()
                .is_empty()
        );
        assert!(
            torrent(vec![("url-list", Item::from(5))])
                .web_seeds()
                .is_empty()
        );
    }

    #[test]
    fn creation_date_comment_and_created_by() {
        let torrent = torrent(vec![
            ("creation date", Item::from(1_700_000_000)),
            ("comment", Item::from("a note")),
            ("created by", Item::from("maker 1.0")),
        ]);
        assert_eq!(torrent.creation_date(), Some(1_700_000_000));
        assert_eq!(torrent.comment(), Some("a note"));
        assert_eq!(torrent.created_by(), Some("maker 1.0"));
    }

    #[test]
    fn hints_of_the_wrong_type_are_skipped() {
        let torrent = torrent(vec![
            ("announce", Item::from(1)),
            ("creation date", Item::from("yesterday")),
            ("comment", Item::list([])),
            ("created by", Item::from(2)),
        ]);
        assert_eq!(torrent.announce(), None);
        assert_eq!(torrent.creation_date(), None);
        assert_eq!(torrent.comment(), None);
        assert_eq!(torrent.created_by(), None);
    }

    #[test]
    fn comments_prefer_their_utf8_variant_and_are_read_lossily_without() {
        let torrent = torrent(vec![
            ("comment", Item::from(&b"caf\xe9"[..])),
            ("comment.utf-8", Item::from("café")),
            ("created by", Item::from(&b"caf\xe9"[..])),
        ]);
        assert_eq!(torrent.comment(), Some("café"));
        assert_eq!(torrent.created_by(), Some("caf\u{fffd}"));
    }

    #[test]
    fn a_magnet_link_carries_the_hash_name_size_trackers_and_web_seeds() {
        let tiers = Item::list([
            list(&["http://one.example/a", "udp://two.example:6969"]),
            list(&["http://one.example/a", "http://three.example/a"]),
        ]);
        let torrent = torrent(vec![
            ("announce", Item::from("http://old.example/a")),
            ("announce-list", tiers),
            ("url-list", list(&["http://mirror.example/pub/"])),
        ]);
        let magnet = torrent.magnet();
        assert_eq!(magnet.info_hash(), torrent.info_hash());
        assert_eq!(magnet.name(), Some("file.bin"));
        assert_eq!(magnet.length(), Some(10));
        assert_eq!(
            magnet.trackers(),
            [
                "http://one.example/a",
                "udp://two.example:6969",
                "http://three.example/a"
            ]
        );
        assert_eq!(magnet.web_seeds(), ["http://mirror.example/pub/"]);
        assert_eq!(magnet.to_string().parse::<Magnet>().unwrap(), magnet);
    }

    #[test]
    fn a_magnet_link_for_a_torrent_with_one_tracker_or_none() {
        let one = torrent(vec![("announce", Item::from("http://t.example/a"))]);
        assert_eq!(one.magnet().trackers(), ["http://t.example/a"]);
        let none = torrent(vec![]);
        assert!(none.magnet().trackers().is_empty());
        assert_eq!(
            none.magnet().to_string(),
            format!("magnet:?xt=urn:btih:{}&dn=file.bin&xl=10", none.info_hash())
        );
    }

    #[test]
    fn info_from_peers_joins_the_trackers_of_its_magnet_link() {
        let raw = info().encode();
        let link = Magnet::new(InfoHash::of(&raw))
            .with_tracker("http://one.example/a")
            .with_tracker("udp://two.example:6969")
            .with_web_seed("http://mirror.example/pub/");
        let read = || Info::from_bytes(&raw).unwrap();
        let torrent = Metainfo::from_magnet(read(), &link).unwrap();
        assert_eq!(torrent.info().as_bytes(), raw);
        assert_eq!(
            torrent.tracker_tiers(),
            [["http://one.example/a"], ["udp://two.example:6969"]]
        );
        assert_eq!(torrent.web_seeds(), ["http://mirror.example/pub/"]);
        assert_eq!(torrent.magnet().trackers(), link.trackers());

        let other = Magnet::new(InfoHash::of(b"another torrent"));
        assert_eq!(Metainfo::from_magnet(read(), &other), None);
    }

    #[test]
    fn the_bytes_say_the_same_and_keep_the_info_as_it_is() {
        // A key nobody knows, and keys out of order: another writer would
        // put them right, and the torrent would be another one.
        let raw = b"d6:lengthi10e5:zebra1:x4:name1:a12:piece lengthi16384e6:pieces20:01234567890123456789e";
        let mut bytes = b"d7:comment2:hi4:info".to_vec();
        bytes.extend(raw);
        bytes.extend(b"e");
        let plain = Metainfo::from_bytes(&bytes).unwrap();
        let magnet = plain
            .magnet()
            .with_tracker("http://a/x")
            .with_tracker("udp://b:1")
            .with_web_seed("http://c/");
        let from_magnet = Metainfo::from_magnet(plain.info().clone(), &magnet).unwrap();
        let all = Metainfo {
            announce: Some("http://z/".to_owned()),
            creation_date: Some(-5),
            comment: Some("hello".to_owned()),
            created_by: Some("somebody".to_owned()),
            ..from_magnet.clone()
        };
        for torrent in [plain, from_magnet, all] {
            let bytes = torrent.to_bytes();
            assert_eq!(Metainfo::from_bytes(&bytes).as_ref(), Ok(&torrent));
            assert!(bytes.windows(raw.len()).any(|part| part == raw));
            assert_eq!(Metainfo::from_bytes(&bytes).unwrap().to_bytes(), bytes);
        }
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let torrent = torrent(vec![
            ("encoding", Item::from("UTF-8")),
            ("nodes", Item::list([])),
            ("zzz", Item::dict([("deep", Item::list([Item::from(1)]))])),
        ]);
        assert_eq!(torrent.info().total_length(), 10);
    }
}
