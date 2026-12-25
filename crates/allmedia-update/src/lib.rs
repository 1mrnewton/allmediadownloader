//! Finds, downloads and checks a new version of an app. It installs nothing.

mod link;
mod manifest;
mod sha256;
mod system;
mod version;

pub use manifest::{BadManifest, Manifest, Package};
pub use sha256::{BadSha256, Sha256};
pub use system::{System, UnknownSystem};
pub use version::{BadVersion, Version};
