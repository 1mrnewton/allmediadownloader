//! What a node keeps from one run to the next: its id and nodes to start
//! from.
//!
//! The bytes are: a mark, a version, the id, the number of nodes (two bytes),
//! 26 bytes for each node, and the SHA-1 of all that.

use super::id::{Contact, NodeId};
use super::routing::K;
use crate::InfoHash;

const MARK: &[u8; 6] = b"AMDDHT";
const VERSION: u8 = 1;

/// The most nodes that are saved: a full routing table.
const MAX_NODES: usize = NodeId::BITS * K;

/// The saved state of a node.
///
/// ```
/// use allmedia_torrent::dht::{NodeId, Saved};
///
/// let saved = Saved { id: NodeId::new([7; 20]), nodes: Vec::new() };
/// let bytes = saved.to_bytes();
/// assert_eq!(Saved::from_bytes(&bytes), Some(saved));
/// assert_eq!(Saved::from_bytes(b"something else"), None);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// The id the node goes by. It keeps the id, so that others still know
    /// it after a restart.
    pub id: NodeId,
    /// Nodes that were good.
    pub nodes: Vec<Contact>,
}

impl Saved {
    /// The bytes to write to a file.
    pub fn to_bytes(&self) -> Vec<u8> {
        let nodes = &self.nodes[..self.nodes.len().min(MAX_NODES)];
        let mut bytes = MARK.to_vec();
        bytes.push(VERSION);
        bytes.extend_from_slice(self.id.as_ref());
        // At most 1280, so nothing is cut off.
        bytes.extend_from_slice(&(nodes.len() as u16).to_be_bytes());
        for node in nodes {
            bytes.extend_from_slice(&node.to_compact());
        }
        bytes.extend_from_slice(&checksum(&bytes));
        bytes
    }

    /// Reads them back. `None` if they are damaged, cut off, or from a
    /// version this one does not know; a node then starts afresh.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (content, sum) = bytes.split_last_chunk::<20>()?;
        if checksum(content) != *sum {
            return None;
        }
        let rest = content.strip_prefix(MARK)?;
        let (version, rest) = rest.split_first()?;
        let (id, rest) = rest.split_first_chunk::<{ NodeId::LEN }>()?;
        let (count, nodes) = rest.split_first_chunk::<2>()?;
        let count = usize::from(u16::from_be_bytes(*count));
        let (nodes, left) = nodes.as_chunks::<{ Contact::COMPACT_LEN }>();
        let is_whole = nodes.len() == count && left.is_empty();
        if *version != VERSION || count > MAX_NODES || !is_whole {
            return None;
        }
        Some(Self {
            id: NodeId::new(*id),
            nodes: nodes
                .iter()
                .filter_map(|node| Contact::from_compact(node))
                .collect(),
        })
    }
}

/// The SHA-1, against damage and not against forgery.
fn checksum(bytes: &[u8]) -> [u8; 20] {
    *InfoHash::of(bytes).as_bytes()
}
