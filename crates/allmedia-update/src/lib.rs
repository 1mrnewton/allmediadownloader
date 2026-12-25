//! Finds, downloads and checks a new version of an app. It installs nothing.

mod sha256;
mod version;

pub use sha256::{BadSha256, Sha256};
pub use version::{BadVersion, Version};
