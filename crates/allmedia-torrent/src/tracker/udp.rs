//! The packets of UDP trackers (BEP 15), with the option that carries the
//! path of a tracker link (BEP 41).
//!
//! A client connects first and gets a connection id, which every other
//! request has to carry. Requests and replies are matched by a transaction
//! id that the client draws at random.
//!
//! ```
//! use allmedia_torrent::tracker::udp::{Family, Request, Response};
//!
//! let request = Request::Connect { transaction_id: 0x0102_0304 };
//! assert_eq!(request.to_bytes(), b"\0\0\x04\x17\x27\x10\x19\x80\0\0\0\0\x01\x02\x03\x04");
//!
//! let packet = b"\0\0\0\0\x01\x02\x03\x04\0\0\0\0\0\0\0\x07";
//! let response = Response::read(packet, 0x0102_0304, Family::V4)?;
//! assert_eq!(response, Response::Connect { transaction_id: 0x0102_0304, connection_id: 7 });
//! // The same packet does not answer another request.
//! assert!(Response::read(packet, 5, Family::V4).is_err());
//! # Ok::<(), allmedia_torrent::tracker::Error>(())
//! ```

use std::fmt;
use std::net::{IpAddr, SocketAddr};

use super::link::Link;
use super::reply::{Peers, Wording, canonical, message};
use super::{Announce, Error, Event, MAX_SCRAPE_HASHES, Peer, Reply, Swarm};
use crate::{InfoHash, PeerId};

/// What a connect request starts with, in place of a connection id.
pub const PROTOCOL_ID: u64 = 0x0417_2710_1980;

/// The number that says what a packet is.
mod action {
    pub(super) const CONNECT: u32 = 0;
    pub(super) const ANNOUNCE: u32 = 1;
    pub(super) const SCRAPE: u32 = 2;
    pub(super) const ERROR: u32 = 3;
}

/// The options that can follow an announce request (BEP 41).
mod option {
    pub(super) const END: u8 = 0;
    pub(super) const NOTHING: u8 = 1;
    pub(super) const URL_DATA: u8 = 2;
}

/// The number of peers wanted that leaves it to the tracker: -1.
const ANY_NUMBER: u32 = u32::MAX;

/// The kind of address a packet travels between. A tracker lists peers of
/// the same kind, and nothing in its packet says which that is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    /// IPv4: six bytes for each peer.
    V4,
    /// IPv6: eighteen bytes for each peer.
    V6,
}

impl Family {
    /// The family of the tracker's address. An IPv4 address written as an
    /// IPv6 one is IPv4 on the wire.
    pub fn of(address: &SocketAddr) -> Self {
        match address.ip().to_canonical() {
            IpAddr::V4(_) => Self::V4,
            IpAddr::V6(_) => Self::V6,
        }
    }
}

/// The path and query of a tracker link, as an announce carries them to a
/// UDP tracker (BEP 41): a private tracker has its passkey there. `Debug`
/// shows only the length.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct UrlData(Vec<u8>);

impl UrlData {
    /// Any bytes. Empty means that the packet carries no option.
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    /// What there is to send for `link`: nothing if it has no path but `/`
    /// and no query.
    pub fn of_link(link: &str) -> Self {
        let Some(link) = Link::parse(link) else {
            return Self::default();
        };
        match link.query {
            Some(query) => Self(format!("{}?{query}", link.path).into_bytes()),
            None if link.path == "/" => Self::default(),
            None => Self::new(link.path),
        }
    }

    /// The bytes. They can hold a secret.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for UrlData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UrlData({} bytes)", self.0.len())
    }
}

/// A packet from a client to a tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Asks for a connection id.
    Connect {
        /// Returned with the answer.
        transaction_id: u32,
    },
    /// Announces, and asks for peers.
    Announce {
        /// From the answer to a connect request.
        connection_id: u64,
        /// Returned with the answer.
        transaction_id: u32,
        /// What to say. [`Announce::tracker_id`] has no place in UDP and is
        /// not sent. Nor is an address: the tracker sees where the packet
        /// comes from.
        announce: Announce,
        /// Path and query of the tracker's link.
        url_data: UrlData,
    },
    /// Asks for the counts of torrents.
    Scrape {
        /// From the answer to a connect request.
        connection_id: u64,
        /// Returned with the answer.
        transaction_id: u32,
        /// The torrents, 1 to [`MAX_SCRAPE_HASHES`].
        info_hashes: Vec<InfoHash>,
    },
}

impl Request {
    /// The packet.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(128);
        match self {
            Self::Connect { transaction_id } => {
                push_head(&mut out, PROTOCOL_ID, action::CONNECT, *transaction_id);
            }
            Self::Announce {
                connection_id,
                transaction_id,
                announce,
                url_data,
            } => {
                push_head(&mut out, *connection_id, action::ANNOUNCE, *transaction_id);
                out.extend_from_slice(announce.info_hash.as_bytes());
                out.extend_from_slice(announce.peer_id.as_bytes());
                out.extend_from_slice(&announce.downloaded.to_be_bytes());
                out.extend_from_slice(&announce.left.to_be_bytes());
                out.extend_from_slice(&announce.uploaded.to_be_bytes());
                out.extend_from_slice(&announce.event.number().to_be_bytes());
                // The address: "the one this packet comes from".
                out.extend_from_slice(&[0; 4]);
                out.extend_from_slice(&announce.key.to_be_bytes());
                // Signed on the wire.
                let num_want = announce
                    .num_want
                    .map_or(ANY_NUMBER, |number| number.min(i32::MAX as u32));
                out.extend_from_slice(&num_want.to_be_bytes());
                out.extend_from_slice(&announce.port.to_be_bytes());
                for part in url_data.0.chunks(usize::from(u8::MAX)) {
                    out.push(option::URL_DATA);
                    // A chunk is at most 255 bytes long.
                    out.push(part.len() as u8);
                    out.extend_from_slice(part);
                }
            }
            Self::Scrape {
                connection_id,
                transaction_id,
                info_hashes,
            } => {
                push_head(&mut out, *connection_id, action::SCRAPE, *transaction_id);
                for info_hash in info_hashes {
                    out.extend_from_slice(info_hash.as_bytes());
                }
            }
        }
        out
    }

    /// The transaction id and the action of the packet that answers this one.
    #[cfg(feature = "net")]
    pub(super) fn expects(&self) -> (u32, u32) {
        match self {
            Self::Connect { transaction_id } => (*transaction_id, action::CONNECT),
            Self::Announce { transaction_id, .. } => (*transaction_id, action::ANNOUNCE),
            Self::Scrape { transaction_id, .. } => (*transaction_id, action::SCRAPE),
        }
    }

    /// Reads a packet the way a tracker does. Bytes after what is known are
    /// ignored, as BEP 15 asks.
    pub fn read(packet: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader::new(packet, 16)?;
        let connection_id = reader.u64();
        let action = reader.u32();
        let transaction_id = reader.u32();
        match action {
            action::CONNECT if connection_id == PROTOCOL_ID => Ok(Self::Connect { transaction_id }),
            action::CONNECT => Err(Error::ProtocolId(connection_id)),
            action::ANNOUNCE => {
                reader.need(98)?;
                let info_hash = InfoHash::new(reader.array());
                let peer_id = PeerId::new(reader.array());
                let mut announce = Announce::new(info_hash, peer_id, 0);
                announce.downloaded = reader.u64();
                announce.left = reader.u64();
                announce.uploaded = reader.u64();
                announce.event = Event::from_number(reader.u32())
                    .ok_or(Error::Malformed("the event has a number above 3"))?;
                let _address = reader.u32();
                announce.key = reader.u32();
                // Any negative number means the same as -1.
                announce.num_want = Some(reader.u32()).filter(|number| *number <= i32::MAX as u32);
                announce.port = u16::from_be_bytes(reader.array());
                Ok(Self::Announce {
                    connection_id,
                    transaction_id,
                    announce,
                    url_data: UrlData(url_data(reader.rest)),
                })
            }
            action::SCRAPE => {
                let (hashes, _) = reader.rest.as_chunks::<{ InfoHash::LEN }>();
                if !(1..=MAX_SCRAPE_HASHES).contains(&hashes.len()) {
                    return Err(Error::HashCount(hashes.len()));
                }
                Ok(Self::Scrape {
                    connection_id,
                    transaction_id,
                    info_hashes: hashes.iter().copied().map(InfoHash::new).collect(),
                })
            }
            other => Err(Error::Action(other)),
        }
    }
}

fn push_head(out: &mut Vec<u8>, connection_id: u64, action: u32, transaction_id: u32) {
    out.extend_from_slice(&connection_id.to_be_bytes());
    out.extend_from_slice(&action.to_be_bytes());
    out.extend_from_slice(&transaction_id.to_be_bytes());
}

/// Joins the URL data among the options. An option that is cut off ends the
/// list.
fn url_data(mut options: &[u8]) -> Vec<u8> {
    let mut data = Vec::new();
    while let Some((&kind, rest)) = options.split_first() {
        options = rest;
        match kind {
            option::END => break,
            option::NOTHING => continue,
            _ => {}
        }
        let Some((&length, rest)) = options.split_first() else {
            break;
        };
        let Some((value, rest)) = rest.split_at_checked(usize::from(length)) else {
            break;
        };
        if kind == option::URL_DATA {
            data.extend_from_slice(value);
        }
        options = rest;
    }
    data
}

/// A packet from a tracker to a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    /// The answer to a connect request.
    Connect {
        /// From the request.
        transaction_id: u32,
        /// What further requests have to carry. A client may use it for one
        /// minute.
        connection_id: u64,
    },
    /// The answer to an announce.
    Announce {
        /// From the request.
        transaction_id: u32,
        /// Seconds until the next announce, as the tracker wrote it.
        /// [`Response::into_reply`] brings it within bounds.
        interval: u32,
        /// Peers that are still downloading.
        leechers: u32,
        /// Peers that have the whole torrent.
        seeders: u32,
        /// Peers to connect to. Reading keeps at most
        /// [`MAX_PEERS`](super::MAX_PEERS) and drops those that nothing can
        /// connect to, such as port 0. In a packet over IPv6 an IPv4 peer is
        /// an IPv4-mapped address (`::ffff:192.0.2.1`), and stays one here;
        /// [`Response::into_reply`] makes it a plain one.
        peers: Vec<SocketAddr>,
    },
    /// The answer to a scrape.
    Scrape {
        /// From the request.
        transaction_id: u32,
        /// The counts, in the order the request named the torrents.
        swarms: Vec<Swarm>,
    },
    /// The tracker refuses a request of any kind.
    Error {
        /// From the request.
        transaction_id: u32,
        /// Why, in words.
        message: String,
    },
}

impl Response {
    /// The request this answers.
    pub fn transaction_id(&self) -> u32 {
        match self {
            Self::Connect { transaction_id, .. }
            | Self::Announce { transaction_id, .. }
            | Self::Scrape { transaction_id, .. }
            | Self::Error { transaction_id, .. } => *transaction_id,
        }
    }

    /// The number that says what the packet is.
    pub(super) fn action(&self) -> u32 {
        match self {
            Self::Connect { .. } => action::CONNECT,
            Self::Announce { .. } => action::ANNOUNCE,
            Self::Scrape { .. } => action::SCRAPE,
            Self::Error { .. } => action::ERROR,
        }
    }

    /// The packet. Peers follow in the form of their own address, so all of
    /// them must be of the family the packet travels in.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32);
        out.extend_from_slice(&self.action().to_be_bytes());
        out.extend_from_slice(&self.transaction_id().to_be_bytes());
        match self {
            Self::Connect { connection_id, .. } => {
                out.extend_from_slice(&connection_id.to_be_bytes());
            }
            Self::Announce {
                interval,
                leechers,
                seeders,
                peers,
                ..
            } => {
                for number in [interval, leechers, seeders] {
                    out.extend_from_slice(&number.to_be_bytes());
                }
                for peer in peers {
                    match peer.ip() {
                        IpAddr::V4(ip) => out.extend_from_slice(&ip.octets()),
                        IpAddr::V6(ip) => out.extend_from_slice(&ip.octets()),
                    }
                    out.extend_from_slice(&peer.port().to_be_bytes());
                }
            }
            Self::Scrape { swarms, .. } => {
                for swarm in swarms {
                    for number in [swarm.complete, swarm.downloaded, swarm.incomplete] {
                        out.extend_from_slice(&number.to_be_bytes());
                    }
                }
            }
            Self::Error { message, .. } => out.extend_from_slice(message.as_bytes()),
        }
        out
    }

    /// Reads the packet that answers the request `transaction_id`, sent to a
    /// tracker at an address of `family`.
    ///
    /// The transaction id is looked at first: a packet with another one is
    /// [`Error::TransactionId`] whatever else it holds.
    pub fn read(packet: &[u8], transaction_id: u32, family: Family) -> Result<Self, Error> {
        Self::read_worded(packet, transaction_id, family, &message)
    }

    /// [`Response::read`] with another way to make the tracker's text
    /// presentable.
    pub(super) fn read_worded(
        packet: &[u8],
        transaction_id: u32,
        family: Family,
        wording: &Wording<'_>,
    ) -> Result<Self, Error> {
        let mut reader = Reader::new(packet, 8)?;
        let action = reader.u32();
        let found = reader.u32();
        if found != transaction_id {
            return Err(Error::TransactionId {
                expected: transaction_id,
                found,
            });
        }
        match action {
            action::CONNECT => {
                reader.need(16)?;
                Ok(Self::Connect {
                    transaction_id,
                    connection_id: reader.u64(),
                })
            }
            action::ANNOUNCE => {
                reader.need(20)?;
                let interval = reader.u32();
                let leechers = reader.u32();
                let seeders = reader.u32();
                let mut peers = Peers::default();
                match family {
                    Family::V4 => peers.add_compact_v4(reader.rest)?,
                    Family::V6 => peers.add_compact_v6(reader.rest)?,
                }
                Ok(Self::Announce {
                    transaction_id,
                    interval,
                    leechers,
                    seeders,
                    peers: peers.into_addresses(),
                })
            }
            action::SCRAPE => {
                let (entries, _) = reader.rest.as_chunks::<12>();
                let swarms = entries.iter().take(MAX_SCRAPE_HASHES).map(|entry| {
                    let mut reader = Reader {
                        rest: entry,
                        length: entry.len(),
                    };
                    let complete = reader.u32();
                    let downloaded = reader.u32();
                    let incomplete = reader.u32();
                    Swarm {
                        complete,
                        incomplete,
                        downloaded,
                    }
                });
                Ok(Self::Scrape {
                    transaction_id,
                    swarms: swarms.collect(),
                })
            }
            action::ERROR => Ok(Self::Error {
                transaction_id,
                message: wording(reader.rest),
            }),
            other => Err(Error::Action(other)),
        }
    }

    /// The answer to an announce in the form HTTP replies have too. A packet
    /// that refuses is [`Error::Failure`], one of another kind
    /// [`Error::Action`].
    pub fn into_reply(self) -> Result<Reply, Error> {
        match self {
            Self::Announce {
                interval,
                leechers,
                seeders,
                peers,
                ..
            } => {
                let peers = peers.into_iter().map(|address| Peer {
                    address: canonical(address),
                    id: None,
                });
                let mut reply = Reply::new(Some(interval.into()), None, peers.collect());
                reply.complete = Some(seeders);
                reply.incomplete = Some(leechers);
                Ok(reply)
            }
            other => Err(other.unexpected()),
        }
    }

    /// The error that this packet is where another kind was due.
    pub(super) fn unexpected(self) -> Error {
        match self {
            Self::Error { message, .. } if message.is_empty() => {
                Error::Failure("no reason given".to_owned())
            }
            Self::Error { message, .. } => Error::Failure(message),
            other => Error::Action(other.action()),
        }
    }
}

/// Takes big-endian numbers off the front of a packet. What is missing reads
/// as zeros, so the length has to be checked first ([`Reader::need`]).
struct Reader<'a> {
    rest: &'a [u8],
    /// Of the whole packet.
    length: usize,
}

impl<'a> Reader<'a> {
    /// Fails if the packet is shorter than `needed`.
    fn new(packet: &'a [u8], needed: usize) -> Result<Self, Error> {
        let reader = Self {
            rest: packet,
            length: packet.len(),
        };
        reader.need(needed)?;
        Ok(reader)
    }

    /// Fails if the whole packet is shorter than `needed`.
    fn need(&self, needed: usize) -> Result<(), Error> {
        if self.length < needed {
            return Err(Error::Truncated {
                needed,
                found: self.length,
            });
        }
        Ok(())
    }

    fn array<const N: usize>(&mut self) -> [u8; N] {
        match self.rest.split_first_chunk::<N>() {
            Some((array, rest)) => {
                self.rest = rest;
                *array
            }
            None => [0; N],
        }
    }

    fn u32(&mut self) -> u32 {
        u32::from_be_bytes(self.array())
    }

    fn u64(&mut self) -> u64 {
        u64::from_be_bytes(self.array())
    }
}
