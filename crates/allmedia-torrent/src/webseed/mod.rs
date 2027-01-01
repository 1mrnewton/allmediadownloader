//! Web seeds (BEP 19): ordinary web servers that have the files of a torrent.
//!
//! A torrent names them under `url-list`
//! ([`Metainfo::web_seeds`](crate::Metainfo::web_seeds)), a magnet link under
//! `ws` ([`Magnet::web_seeds`](crate::Magnet::web_seeds)). They know nothing
//! of pieces. They are asked for ranges of files over HTTP, and what comes is
//! checked like the pieces of any peer.
//!
//! This module is the part without sockets:
//!
//! - [`WebSeed`] says at which address each file of a torrent is.
//! - [`Run`] says which bytes of which files some blocks in a row consist of,
//!   and cuts what comes into those blocks.
//! - [`Reply`] looks at whether a server has sent what it was asked for, and
//!   [`Fault`] names what can be wrong with it.
//!
//! With the feature `net` the sessions use it by themselves. Whoever sends the
//! requests has to see to it that a torrent can't lead them to the user's
//! router: the sessions ask `is_private` and `is_local_host` of `allmedia-net`.
//!
//! ```
//! use allmedia_torrent::Metainfo;
//! use allmedia_torrent::peer::Block;
//! use allmedia_torrent::webseed::{Run, WebSeed};
//!
//! let bytes = b"d4:infod6:lengthi5e4:name5:a b.c12:piece lengthi16384e\
//!     6:pieces20:01234567890123456789e8:url-list19:http://h.example/x/e";
//! let torrent = Metainfo::from_bytes(bytes)?;
//! let seed = WebSeed::new(&torrent.web_seeds()[0]).expect("an http address");
//! assert_eq!(seed.file(torrent.info(), 0).as_deref(), Some("http://h.example/x/a%20b.c"));
//!
//! let block = Block { index: 0, begin: 0, length: 5 };
//! let mut run = Run::new(torrent.info(), &[block]).expect("a block of the torrent");
//! let part = run.part().expect("something to ask for");
//! assert_eq!((part.file, part.range), (0, 0..5));
//! run.push(b"hello");
//! assert_eq!(run.take(), Some((block, b"hello".to_vec())));
//! assert_eq!(run.part(), None);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # What is asked for
//!
//! A piece can reach into a file that is not wanted. To check the piece all
//! of it is needed, so those bytes of the file are asked for, and none beyond
//! them. If the files begin with a piece of their own, nothing of an unwanted
//! file is ever asked for. Padding files ([BEP 47](crate::metainfo::File::is_padding))
//! are zeros and never asked for either.
//!
//! # Servers without ranges
//!
//! Some servers send the whole file whatever part one asks for. Such an
//! answer is taken if the request happened to be for the whole file.
//! Otherwise the server has [no ranges](Fault::NoRanges), and that is final.
//!
//! Nothing is done to ask such a server for whole files only. A piece can be
//! checked only as a whole, and files seldom begin and end where pieces do, so
//! one would have to load bytes to throw them away. In a session such a server
//! can give a torrent that fits into one request. Of a larger one, however
//! small its files are, it is sooner or later asked for a part.

mod address;
mod reply;
mod run;

pub use self::address::WebSeed;
pub use self::reply::{Fault, Reply};
pub use self::run::{Part, Run};
