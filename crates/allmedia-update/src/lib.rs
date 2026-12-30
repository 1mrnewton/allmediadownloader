//! Finds a new version of an app, downloads the file for this system and
//! checks it. It puts nothing in place and starts nothing.
//!
//! [`Updates::check`] reads a signed manifest and says whether there is a
//! newer version, [`Updates::download`] fetches its file, and
//! [`Updates::ready`] gives out a file that is whole and right, also after a
//! restart. Without a key or an address, which this crate does not bring, it
//! is off and makes no request.
//!
//! The README has an example, the manifest field by field, and what is left
//! to do for each system.

mod download;
mod error;
mod folder;
mod install;
mod link;
mod manifest;
mod sha256;
mod system;
mod updates;
mod version;

pub use error::Error;
pub use install::{AppImage, Install, InstallError, Installed, Running, wait_for_old_version};
pub use manifest::{BadManifest, Manifest, Package};
pub use sha256::{BadSha256, Sha256};
pub use system::{System, UnknownSystem};
pub use updates::{Check, Config, News, Ready, Release, Updates};
pub use version::{BadVersion, Version};

// Part of this crate's interface.
pub use allmedia_signed::{PublicKey, Refusal};

/// The example in the README is compiled with the doc tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}
