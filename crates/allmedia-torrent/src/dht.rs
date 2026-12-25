//! The distributed hash table (BEP 5): finding peers without a tracker. In
//! work: the parts are here, the node that joins them is not.

#![allow(dead_code, unused_imports, reason = "used by the parts still to come")]

mod id;
pub mod krpc;
mod lookup;
mod routing;
mod rules;

pub use id::{Contact, NodeId};
pub use lookup::{MAX_PEERS, MAX_QUERIES};
pub use rules::AddressRules;
