//! HTTP trackers: the links to ask and the bencoded replies (BEP 3, 7, 23
//! and 48).
//!
//! ```
//! use allmedia_torrent::tracker::{Announce, Event, http};
//! use allmedia_torrent::{InfoHash, PeerId};
//!
//! let id = PeerId::with_suffix(*b"abcdefghijkl");
//! let mut announce = Announce::new(InfoHash::new(*b"%&\0def0123456789abcd"), id, 6881);
//! announce.left = 5;
//! announce.event = Event::Started;
//! let link = http::announce_url("http://t.example/announce?user=7", &announce)?;
//! assert_eq!(
//!     link,
//!     "http://t.example/announce?user=7&info_hash=%25%26%00def0123456789abcd\
//!      &peer_id=-AM0100-abcdefghijkl&port=6881&uploaded=0&downloaded=0&left=5\
//!      &compact=1&key=00000000&event=started"
//! );
//!
//! let reply = http::read_announce(b"d8:intervali900e5:peers6:\xc0\0\x02\x01\x1a\xe1e")?;
//! assert_eq!(reply.interval.as_secs(), 900);
//! assert_eq!(reply.peers[0].address.to_string(), "192.0.2.1:6881");
//! # Ok::<(), allmedia_torrent::tracker::Error>(())
//! ```

use std::fmt::Write;
use std::net::IpAddr;

use super::link::Link;
use super::reply::{Peers, Wording, message, tracker_id};
use super::{Announce, Error, MAX_SCRAPE_HASHES, Reply, Swarm, TrackerName};
use crate::bencode::{self, Kind, Value};
use crate::magnet::percent;
use crate::{InfoHash, PeerId};

/// The link that carries `announce` to the tracker behind `link`.
///
/// What the link has for a query already is kept in front, since a passkey
/// can be there. The result holds everything `link` holds, so it is not for
/// showing.
pub fn announce_url(link: &str, announce: &Announce) -> Result<String, Error> {
    let parts = http_link(link)?;
    let mut url = parts.open_query(parts.path);
    push_bytes(&mut url, "info_hash", announce.info_hash.as_bytes());
    push_bytes(&mut url, "&peer_id", announce.peer_id.as_bytes());
    let Announce {
        port,
        uploaded,
        downloaded,
        left,
        key,
        ..
    } = announce;
    push(
        &mut url,
        format_args!(
            "&port={port}&uploaded={uploaded}&downloaded={downloaded}&left={left}\
             &compact=1&key={key:08x}"
        ),
    );
    if let Some(event) = announce.event.as_str() {
        push(&mut url, format_args!("&event={event}"));
    }
    if let Some(num_want) = announce.num_want {
        push(&mut url, format_args!("&numwant={num_want}"));
    }
    if let Some(tracker_id) = &announce.tracker_id {
        push_bytes(&mut url, "&trackerid", tracker_id);
    }
    Ok(url)
}

/// The link that asks the tracker behind the announce link `link` for the
/// counts of up to [`MAX_SCRAPE_HASHES`] torrents.
///
/// The convention (BEP 48): where the last segment of the path begins with
/// `announce`, that word becomes `scrape`. A tracker whose link has no such
/// segment cannot be scraped.
pub fn scrape_url(link: &str, info_hashes: &[InfoHash]) -> Result<String, Error> {
    let parts = http_link(link)?;
    if !(1..=MAX_SCRAPE_HASHES).contains(&info_hashes.len()) {
        // Without any, a tracker would send the counts of all it has.
        return Err(Error::HashCount(info_hashes.len()));
    }
    let (folder, rest) = parts
        .path
        .rsplit_once('/')
        .and_then(|(folder, last)| Some((folder, last.strip_prefix("announce")?)))
        .ok_or_else(|| Error::NoScrape(TrackerName::of(link)))?;
    let mut url = parts.open_query(&format!("{folder}/scrape{rest}"));
    for (index, info_hash) in info_hashes.iter().enumerate() {
        let name = if index == 0 {
            "info_hash"
        } else {
            "&info_hash"
        };
        push_bytes(&mut url, name, info_hash.as_bytes());
    }
    Ok(url)
}

fn http_link(link: &str) -> Result<Link<'_>, Error> {
    Link::parse(link)
        .filter(Link::is_http)
        .ok_or_else(|| Error::UnsupportedLink(TrackerName::of(link)))
}

fn push(url: &mut String, text: std::fmt::Arguments<'_>) {
    // Writing to a string does not fail.
    let _ = url.write_fmt(text);
}

/// Adds `name=` and the bytes, each on its own: they are no text.
fn push_bytes(url: &mut String, name: &str, bytes: &[u8]) {
    url.push_str(name);
    url.push('=');
    // As above.
    let _ = percent::encode_bytes(url, bytes, b"");
}

/// Reads the reply to an announce.
///
/// A reply that holds a `failure reason` is [`Error::Failure`]. Peers are
/// read in every form there is: compact (BEP 23), compact IPv6 (`peers6`,
/// BEP 7), and the old list of dictionaries. Of the last, entries that make
/// no sense are left out, and so are those that name a peer by a host name:
/// looking up names that a stranger chose is not this client's job.
/// Everything but the peers may be missing or of the wrong type and then
/// counts as not given.
pub fn read_announce(body: &[u8]) -> Result<Reply, Error> {
    read_announce_worded(body, &message)
}

/// [`read_announce`] with another way to make the tracker's text presentable.
pub(super) fn read_announce_worded(body: &[u8], wording: &Wording<'_>) -> Result<Reply, Error> {
    let value = dictionary(body, wording)?;
    let mut peers = Peers::default();
    match value.get("peers").map(Value::kind) {
        None => {}
        Some(Kind::Bytes(list)) => peers.add_compact_v4(list)?,
        Some(Kind::List(list)) => add_dictionaries(&mut peers, list),
        Some(_) => {
            return Err(Error::Malformed(
                "the peers are neither a string nor a list",
            ));
        }
    }
    if let Some(list) = value.get("peers6") {
        let list = list
            .as_bytes()
            .ok_or(Error::Malformed("the IPv6 peers are not a string"))?;
        peers.add_compact_v6(list)?;
    }

    let int = |key| value.get(key).and_then(Value::as_int);
    let bytes = |key| value.get(key).and_then(Value::as_bytes);
    let mut reply = Reply::new(int("interval"), int("min interval"), peers.into_vec());
    reply.complete = int("complete").and_then(count);
    reply.incomplete = int("incomplete").and_then(count);
    reply.warning = bytes("warning message")
        .map(wording)
        .filter(|warning| !warning.is_empty());
    reply.tracker_id = bytes("tracker id").and_then(tracker_id);
    Ok(reply)
}

fn add_dictionaries(peers: &mut Peers, list: &[Value<'_>]) {
    for peer in list {
        if peers.is_full() {
            break;
        }
        let ip = peer
            .get("ip")
            .and_then(Value::as_str)
            .and_then(|ip| ip.parse::<IpAddr>().ok());
        let port = peer
            .get("port")
            .and_then(Value::as_int)
            .and_then(|port| u16::try_from(port).ok());
        let id = peer
            .get("peer id")
            .and_then(Value::as_bytes)
            .and_then(PeerId::from_slice);
        if let (Some(ip), Some(port)) = (ip, port) {
            peers.add(ip, port, id);
        }
    }
}

/// Reads the reply to a scrape: the torrents the tracker knows and their
/// counts, in the order of the reply. At most [`MAX_SCRAPE_HASHES`] are
/// kept.
pub fn read_scrape(body: &[u8]) -> Result<Vec<(InfoHash, Swarm)>, Error> {
    read_scrape_worded(body, &message)
}

/// [`read_scrape`] with another way to make the tracker's text presentable.
pub(super) fn read_scrape_worded(
    body: &[u8],
    wording: &Wording<'_>,
) -> Result<Vec<(InfoHash, Swarm)>, Error> {
    let value = dictionary(body, wording)?;
    let files = value
        .get("files")
        .and_then(Value::as_dict)
        .ok_or(Error::Malformed("the scrape has no dictionary of torrents"))?;
    let swarms = files.iter().filter_map(|(info_hash, counts)| {
        let number = |key| {
            let number = counts.get(key).and_then(Value::as_int);
            number.and_then(count).unwrap_or(0)
        };
        let swarm = Swarm {
            complete: number("complete"),
            incomplete: number("incomplete"),
            downloaded: number("downloaded"),
        };
        Some((InfoHash::from_slice(info_hash)?, swarm))
    });
    Ok(swarms.take(MAX_SCRAPE_HASHES).collect())
}

/// The dictionary every reply is, unless it says that the request failed.
fn dictionary<'a>(body: &'a [u8], wording: &Wording<'_>) -> Result<Value<'a>, Error> {
    let value = bencode::decode(body)?;
    if value.as_dict().is_none() {
        return Err(Error::Malformed("the reply is not a dictionary"));
    }
    // BEP 48 writes it with an underscore.
    let failure = value
        .get("failure reason")
        .or_else(|| value.get("failure_reason"));
    if let Some(reason) = failure {
        let reason = reason.as_bytes().map(wording).unwrap_or_default();
        return Err(Error::Failure(if reason.is_empty() {
            "no reason given".to_owned()
        } else {
            reason
        }));
    }
    Ok(value)
}

/// A count, if it is one. Some trackers send -1 for "not known".
fn count(number: i64) -> Option<u32> {
    (number >= 0).then(|| number.try_into().unwrap_or(u32::MAX))
}
