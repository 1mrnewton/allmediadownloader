//! Newer values for the constants of the site extractors, without a release.
//!
//! Most of what breaks an extractor is a constant that changed: an id, a
//! version, an address. Extractors read those through a
//! [`PatchSet`](allmedia_extract::PatchSet) with a default. [`Patches`] brings
//! a new one: it fetches a signed file, checks it, keeps it in a cache and
//! hands out its values.
//!
//! ```no_run
//! # async fn f(net: allmedia_net::Net) -> Result<(), Box<dyn std::error::Error>> {
//! use allmedia_extract::ExtractCx;
//! use allmedia_patches::{Config, Patches, Refresh};
//!
//! let mut config = Config::new(net.clone(), "/path/to/cache", "0.1.0".parse()?);
//! config.source = Some("https://files.example/patches.signed".parse()?);
//! config.keys = vec!["d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".parse()?];
//! let patches = Patches::new(config);
//!
//! // At the start, without network.
//! if let Err(e) = patches.load_cached() {
//!     eprintln!("the cached patches are not used: {e}");
//! }
//! let mut cx = ExtractCx::new(net).with_patches(patches.current());
//!
//! // Whenever the caller likes.
//! match patches.refresh().await {
//!     Ok(Refresh::New(values)) => cx = cx.with_patches(values),
//!     Ok(_) => {}
//!     Err(e) => eprintln!("no new patches: {e}"),
//! }
//! # Ok(())
//! # }
//! ```

mod cache;
mod content;
mod error;
mod patches;
mod payload;
mod range;
mod version;

pub use content::{BadPayload, Content};
pub use error::Error;
pub use patches::{Config, Patches, Refresh};
pub use payload::Payload;
pub use range::AppRange;
pub use version::{BadVersion, Version};

// Part of this crate's interface.
pub use allmedia_signed::{Kind, PublicKey, Refusal};
