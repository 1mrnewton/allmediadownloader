//! One envelope for every signed file: what kind it is, its serial number,
//! who signed it and the payload, in one file, under an ed25519 signature.
//!
//! [`verify`] checks a file that came from anywhere and gives out its payload
//! only if all of it is right:
//!
//! ```
//! use allmedia_signed::{Kind, PublicKey, Refusal, verify};
//!
//! # let downloaded: &[u8] = b"<html>404</html>";
//! let keys: Vec<PublicKey> = vec![
//!     "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a".parse().unwrap(),
//! ];
//! let newest_seen = 7;
//! match verify(downloaded, Kind::Patches, &keys, newest_seen) {
//!     Ok(file) => println!("number {}: {} bytes", file.serial(), file.payload().len()),
//!     Err(refusal) => assert_eq!(refusal, Refusal::NotSigned),
//! }
//! ```
//!
//! The README has the bytes of a file one by one. The crate reads and writes
//! no files and makes no requests. Making keys and signing is behind the
//! feature `sign`, off by default.

mod envelope;
mod key;
mod refusal;
// The tests need signed files whatever features are on.
#[cfg(any(feature = "sign", test))]
mod sign;

pub use envelope::{Kind, MAX_LEN, Verified, verify};
pub use key::{BadKey, KeyId, PublicKey};
pub use refusal::Refusal;
#[cfg(any(feature = "sign", test))]
pub use sign::{BadSigningKey, NoRandomness, SigningKey};
