use std::fmt;

use crate::{KeyId, PublicKey, Refusal};

/// The most bytes a signed file has, all in all. What is signed here are small
/// tables and scripts, and a file has to be held in memory to be checked.
pub const MAX_LEN: usize = 256 * 1024;

/// How every signed file begins. It is part of what is signed, so a signature
/// the same key made for something else can't be used here, nor the reverse.
pub(crate) const MAGIC: &[u8; 16] = b"allmedia-signed\0";

pub(crate) const VERSION: u8 = 1;

const SIGNATURE_LEN: usize = 64;

/// What a signed file is for. A file of one kind is never accepted as another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Kind {
    /// Newer values for the constants of the site extractors.
    Patches,
    /// What the newest release is and where to get it.
    Update,
    /// Site extractors as scripts, in place of built-in ones.
    Scripts,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Patches, Self::Update, Self::Scripts];

    /// The name of the kind, as it stands in the file.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Patches => "patches",
            Self::Update => "update",
            Self::Scripts => "scripts",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A file that passed every check of [`verify`], the only way to get one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verified<'a> {
    serial: u64,
    key: KeyId,
    payload: &'a [u8],
}

impl<'a> Verified<'a> {
    /// The number of the file among those of its kind. A newer file has a
    /// higher one.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// The key it is signed with.
    pub fn key(&self) -> KeyId {
        self.key
    }

    /// Exactly the bytes that were signed.
    pub fn payload(&self) -> &'a [u8] {
        self.payload
    }
}

/// Checks a signed file and gives out its payload.
///
/// `keys` are the public keys whose files are accepted, usually one. While a
/// key is being replaced they are the old one and the new one. Without any,
/// every file is refused.
///
/// `min_serial` is the lowest serial number accepted: the highest one seen so
/// far, so that nobody can bring back an old file that was once signed. That
/// very file is accepted again.
///
/// The signature is checked before the kind, the serial number and the
/// payload. A refusal for one of those is therefore about a genuine file.
pub fn verify<'a>(
    bytes: &'a [u8],
    kind: Kind,
    keys: &[PublicKey],
    min_serial: u64,
) -> Result<Verified<'a>, Refusal> {
    if keys.is_empty() {
        return Err(Refusal::NoKeys);
    }
    if bytes.len() > MAX_LEN {
        return Err(Refusal::TooLarge);
    }
    let mut rest = bytes.strip_prefix(MAGIC).ok_or(Refusal::NotSigned)?;
    let [version] = array(&mut rest)?;
    if version != VERSION {
        return Err(Refusal::UnknownVersion(version));
    }
    let [kind_len] = array(&mut rest)?;
    let found = take(&mut rest, kind_len.into())?;
    let serial = u64::from_be_bytes(array(&mut rest)?);
    let key = KeyId(array(&mut rest)?);
    let payload_len = u32::from_be_bytes(array(&mut rest)?);
    // Longer than any file here, if it is more than a `usize` holds.
    let payload = take(&mut rest, payload_len.try_into().unwrap_or(usize::MAX))?;
    let signature: [u8; SIGNATURE_LEN] = array(&mut rest)?;
    if !rest.is_empty() {
        return Err(Refusal::TrailingBytes);
    }

    let message = &bytes[..bytes.len() - SIGNATURE_LEN];
    let mut signers = keys.iter().filter(|k| k.id() == key).peekable();
    if signers.peek().is_none() {
        return Err(Refusal::UnknownKey(key));
    }
    if !signers.any(|k| k.signed(message, &signature)) {
        return Err(Refusal::BadSignature);
    }

    if found != kind.name().as_bytes() {
        return Err(Refusal::WrongKind {
            found: String::from_utf8_lossy(found).into_owned(),
        });
    }
    if serial < min_serial {
        return Err(Refusal::OldSerial {
            serial,
            min: min_serial,
        });
    }
    Ok(Verified {
        serial,
        key,
        payload,
    })
}

/// Takes the next `len` bytes off `rest`.
fn take<'a>(rest: &mut &'a [u8], len: usize) -> Result<&'a [u8], Refusal> {
    let (taken, left) = rest.split_at_checked(len).ok_or(Refusal::CutShort)?;
    *rest = left;
    Ok(taken)
}

fn array<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N], Refusal> {
    let (taken, left) = rest.split_first_chunk().ok_or(Refusal::CutShort)?;
    *rest = left;
    Ok(*taken)
}
