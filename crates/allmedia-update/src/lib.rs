//! Finds, downloads and checks a new version of an app. It installs nothing.

mod download;
mod error;
mod folder;
mod link;
mod manifest;
mod sha256;
mod system;
mod updates;
mod version;

pub use error::Error;
pub use manifest::{BadManifest, Manifest, Package};
pub use sha256::{BadSha256, Sha256};
pub use system::{System, UnknownSystem};
pub use updates::{Check, Config, News, Ready, Release, Updates};
pub use version::{BadVersion, Version};

// Part of this crate's interface.
pub use allmedia_signed::{PublicKey, Refusal};
