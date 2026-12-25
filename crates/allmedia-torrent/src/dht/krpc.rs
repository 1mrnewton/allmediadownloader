//! KRPC, the messages of the DHT (BEP 5): one bencoded dictionary in one UDP
//! packet, which is a query, a reply or an error.
//!
//! ```
//! use allmedia_torrent::dht::NodeId;
//! use allmedia_torrent::dht::krpc::{Body, Message, Query, Question};
//!
//! let packet = b"d1:ad2:id20:abcdefghij0123456789e1:q4:ping1:t2:aa1:y1:qe";
//! let message = Message::read(packet).unwrap();
//! assert_eq!(message.transaction, b"aa");
//! assert_eq!(
//!     message.body,
//!     Body::Query(Query {
//!         id: NodeId::new(*b"abcdefghij0123456789"),
//!         question: Question::Ping,
//!     })
//! );
//! assert_eq!(message.to_bytes(), packet);
//! ```
//!
//! Keys that are not known are passed over. IPv4 only: the keys of BEP 32
//! are among those passed over.

use std::fmt;
use std::net::SocketAddrV4;

use super::id::{Contact, NodeId, compact_address, read_compact_address};
use crate::InfoHash;
use crate::bencode::{self, Item, Value};

/// The longest transaction id that is read. The one who asks chooses it, and
/// everybody uses 2 to 8 bytes.
pub const MAX_TRANSACTION: usize = 32;

/// The longest token that is read. A reply with a longer one counts as a
/// reply without any.
pub const MAX_TOKEN: usize = 64;

/// The longest text of an error that is read, in bytes.
const MAX_ERROR_TEXT: usize = 200;

/// One message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Chosen by the node that asks and sent back by the one that answers.
    pub transaction: Vec<u8>,
    /// Which program sent it: two letters and two characters for the
    /// version. Many leave it out.
    pub version: Option<Vec<u8>>,
    /// What it says.
    pub body: Body,
}

/// What a [`Message`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// Something is asked.
    Query(Query),
    /// The answer.
    Reply(Reply),
    /// There is no answer, and why.
    Error(Refusal),
}

/// A question and who asks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// The id of the node that asks.
    pub id: NodeId,
    /// What it asks.
    pub question: Question,
}

/// The four queries of BEP 5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// Are you there?
    Ping,
    /// Which nodes do you know that are close to `target`?
    FindNode {
        /// The id looked for.
        target: NodeId,
    },
    /// Which peers of this torrent do you know, or else which nodes that are
    /// close to it?
    GetPeers {
        /// The torrent.
        info_hash: InfoHash,
    },
    /// Remember me as a peer of this torrent.
    AnnouncePeer {
        /// The torrent.
        info_hash: InfoHash,
        /// The port the peer listens on. 0 if the query had none, which only
        /// `implied_port` allows.
        port: u16,
        /// Take the port the packet came from in place of `port`.
        implied_port: bool,
        /// From the reply to an earlier `get_peers`.
        token: Vec<u8>,
    },
}

/// An answer. Which fields are there depends on the question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The id of the node that answers.
    pub id: NodeId,
    /// Nodes close to what was asked for.
    pub nodes: Option<CompactNodes>,
    /// Peers of the torrent. Entries that are not six bytes long are left
    /// out when a reply is read.
    pub values: Option<Vec<SocketAddrV4>>,
    /// What to send along with an `announce_peer`.
    pub token: Option<Vec<u8>>,
}

impl Reply {
    /// A reply that holds nothing but the id, which is the answer to `ping`
    /// and `announce_peer`.
    pub fn new(id: NodeId) -> Self {
        Self {
            id,
            nodes: None,
            values: None,
            token: None,
        }
    }
}

/// Nodes as a reply has them: one string with 26 bytes for each.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct CompactNodes(Vec<u8>);

impl CompactNodes {
    /// The nodes. Bytes at the end that do not make a whole one are left
    /// out.
    pub fn iter(&self) -> impl Iterator<Item = Contact> {
        self.0
            .as_chunks::<{ Contact::COMPACT_LEN }>()
            .0
            .iter()
            .filter_map(|node| Contact::from_compact(node))
    }

    /// The bytes as they were received.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl FromIterator<Contact> for CompactNodes {
    fn from_iter<I: IntoIterator<Item = Contact>>(contacts: I) -> Self {
        Self(
            contacts
                .into_iter()
                .flat_map(|contact| contact.to_compact())
                .collect(),
        )
    }
}

impl fmt::Debug for CompactNodes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// Why a query is not answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// One of the codes of BEP 5, or any other number.
    pub code: i64,
    /// A text for people.
    pub text: String,
}

impl Refusal {
    /// "Generic Error".
    pub const GENERIC: i64 = 201;
    /// "Server Error".
    pub const SERVER: i64 = 202;
    /// "Protocol Error": a malformed packet, a bad argument, a bad token.
    pub const PROTOCOL: i64 = 203;
    /// "Method Unknown".
    pub const UNKNOWN_METHOD: i64 = 204;

    pub(super) fn new(code: i64, text: &str) -> Self {
        Self {
            code,
            text: text.to_owned(),
        }
    }
}

/// Why a packet is not a [`Message`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreadable {
    /// It is no message at all, or an answer that makes no sense. Nothing is
    /// to be sent back.
    Noise,
    /// It is a query, but not one that can be answered.
    Query {
        /// The transaction id to send back.
        transaction: Vec<u8>,
        /// What to send back.
        refusal: Refusal,
    },
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Noise => f.write_str("not a DHT message"),
            Self::Query { refusal, .. } => write!(f, "a bad DHT query: {}", refusal.text),
        }
    }
}

impl std::error::Error for Unreadable {}

impl Message {
    /// Reads a packet.
    pub fn read(packet: &[u8]) -> Result<Self, Unreadable> {
        let value = bencode::decode(packet).map_err(|_| Unreadable::Noise)?;
        let transaction = bytes(&value, "t").ok_or(Unreadable::Noise)?;
        if transaction.len() > MAX_TRANSACTION {
            return Err(Unreadable::Noise);
        }
        let body = match bytes(&value, "y") {
            Some(b"q") => match read_query(&value) {
                Ok(query) => Body::Query(query),
                Err(refusal) => {
                    return Err(Unreadable::Query {
                        transaction: transaction.to_vec(),
                        refusal,
                    });
                }
            },
            Some(b"r") => Body::Reply(read_reply(&value).ok_or(Unreadable::Noise)?),
            Some(b"e") => Body::Error(read_refusal(&value).ok_or(Unreadable::Noise)?),
            _ => return Err(Unreadable::Noise),
        };
        Ok(Self {
            transaction: transaction.to_vec(),
            version: bytes(&value, "v").map(<[u8]>::to_vec),
            body,
        })
    }

    /// The packet to send.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut entries = vec![("t", Item::from(&self.transaction[..]))];
        if let Some(version) = &self.version {
            entries.push(("v", Item::from(&version[..])));
        }
        match &self.body {
            Body::Query(query) => {
                let (method, arguments) = query.to_item();
                entries.push(("y", Item::from("q")));
                entries.push(("q", Item::from(method)));
                entries.push(("a", arguments));
            }
            Body::Reply(reply) => {
                entries.push(("y", Item::from("r")));
                entries.push(("r", reply.to_item()));
            }
            Body::Error(refusal) => {
                let list = [Item::from(refusal.code), Item::from(&refusal.text[..])];
                entries.push(("y", Item::from("e")));
                entries.push(("e", Item::list(list)));
            }
        }
        Item::dict(entries).encode()
    }
}

impl Query {
    /// The name of the method and its arguments.
    fn to_item(&self) -> (&'static str, Item) {
        let mut entries = vec![("id", Item::from(self.id.as_ref()))];
        let method = match &self.question {
            Question::Ping => "ping",
            Question::FindNode { target } => {
                entries.push(("target", Item::from(target.as_ref())));
                "find_node"
            }
            Question::GetPeers { info_hash } => {
                entries.push(("info_hash", Item::from(info_hash.as_ref())));
                "get_peers"
            }
            Question::AnnouncePeer {
                info_hash,
                port,
                implied_port,
                token,
            } => {
                entries.push(("info_hash", Item::from(info_hash.as_ref())));
                entries.push(("port", Item::from(i64::from(*port))));
                entries.push(("token", Item::from(&token[..])));
                if *implied_port {
                    entries.push(("implied_port", Item::from(1)));
                }
                "announce_peer"
            }
        };
        (method, Item::dict(entries))
    }
}

impl Reply {
    fn to_item(&self) -> Item {
        let mut entries = vec![("id", Item::from(self.id.as_ref()))];
        if let Some(nodes) = &self.nodes {
            entries.push(("nodes", Item::from(nodes.as_bytes())));
        }
        if let Some(token) = &self.token {
            entries.push(("token", Item::from(&token[..])));
        }
        if let Some(values) = &self.values {
            let peers = values.iter().map(|peer| compact_address(*peer));
            entries.push((
                "values",
                Item::list(peers.map(|peer| Item::from(&peer[..]))),
            ));
        }
        Item::dict(entries)
    }
}

fn bytes<'a>(value: &Value<'a>, key: &str) -> Option<&'a [u8]> {
    value.get(key)?.as_bytes()
}

fn read_query(message: &Value<'_>) -> Result<Query, Refusal> {
    let bad = |text| Refusal::new(Refusal::PROTOCOL, text);
    let method = bytes(message, "q").ok_or_else(|| bad("no method"))?;
    let arguments = message.get("a").ok_or_else(|| bad("no arguments"))?;
    let id = bytes(arguments, "id")
        .and_then(NodeId::from_slice)
        .ok_or_else(|| bad("bad id"))?;
    let info_hash = || {
        bytes(arguments, "info_hash")
            .and_then(InfoHash::from_slice)
            .ok_or_else(|| bad("bad info_hash"))
    };
    let question = match method {
        b"ping" => Question::Ping,
        b"find_node" => Question::FindNode {
            target: bytes(arguments, "target")
                .and_then(NodeId::from_slice)
                .ok_or_else(|| bad("bad target"))?,
        },
        b"get_peers" => Question::GetPeers {
            info_hash: info_hash()?,
        },
        b"announce_peer" => {
            let implied_port = arguments
                .get("implied_port")
                .and_then(Value::as_int)
                .is_some_and(|flag| flag != 0);
            let port = arguments
                .get("port")
                .and_then(Value::as_int)
                .and_then(|port| u16::try_from(port).ok())
                .unwrap_or(0);
            if port == 0 && !implied_port {
                return Err(bad("bad port"));
            }
            Question::AnnouncePeer {
                info_hash: info_hash()?,
                port,
                implied_port,
                token: bytes(arguments, "token")
                    .filter(|token| token.len() <= MAX_TOKEN)
                    .ok_or_else(|| bad("bad token"))?
                    .to_vec(),
            }
        }
        _ => {
            return Err(Refusal::new(Refusal::UNKNOWN_METHOD, "method unknown"));
        }
    };
    Ok(Query { id, question })
}

fn read_reply(message: &Value<'_>) -> Option<Reply> {
    let reply = message.get("r")?;
    Some(Reply {
        id: NodeId::from_slice(bytes(reply, "id")?)?,
        nodes: bytes(reply, "nodes").map(|nodes| CompactNodes(nodes.to_vec())),
        values: reply.get("values").and_then(Value::as_list).map(|values| {
            values
                .iter()
                .filter_map(|peer| read_compact_address(peer.as_bytes()?))
                .collect()
        }),
        token: bytes(reply, "token")
            .filter(|token| token.len() <= MAX_TOKEN)
            .map(<[u8]>::to_vec),
    })
}

fn read_refusal(message: &Value<'_>) -> Option<Refusal> {
    let mut parts = message.get("e")?.as_list()?.iter();
    let code = parts.next()?.as_int()?;
    let text = parts.next().and_then(Value::as_bytes).unwrap_or_default();
    let text = text.get(..MAX_ERROR_TEXT).unwrap_or(text);
    Some(Refusal {
        code,
        text: String::from_utf8_lossy(text).into_owned(),
    })
}
