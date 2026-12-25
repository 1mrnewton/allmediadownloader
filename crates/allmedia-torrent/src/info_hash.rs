//! The 20-byte name of a torrent.

use std::fmt;
use std::str::FromStr;

/// The identity of a version 1 torrent: the SHA-1 of its `info` dictionary,
/// taken over the exact bytes the dictionary had in the `.torrent` file.
///
/// Printed as 40 lower-case hex digits. Parsed from 40 hex digits or from the
/// 32 base32 characters older magnet links use, in either letter case.
///
/// ```
/// use allmedia_torrent::InfoHash;
///
/// let hash: InfoHash = "a9993e364706816aba3e25717850c26c9cd0d89d".parse().unwrap();
/// assert_eq!(hash, InfoHash::of(b"abc"));
/// assert_eq!(hash.to_string(), "a9993e364706816aba3e25717850c26c9cd0d89d");
/// ```
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InfoHash([u8; InfoHash::LEN]);

impl InfoHash {
    /// Length in bytes.
    pub const LEN: usize = 20;

    /// Wraps 20 bytes that are already a hash.
    pub const fn new(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }

    /// Wraps a slice that is already a hash. `None` unless it is 20 bytes long.
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        <[u8; Self::LEN]>::try_from(bytes).ok().map(Self)
    }

    /// Hashes `data` with SHA-1.
    ///
    /// For an info-hash, `data` must be the `info` dictionary exactly as it
    /// stood in the file, not a re-encoding of it.
    pub fn of(data: &[u8]) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, data);
        let mut bytes = [0; Self::LEN];
        // SHA-1 output is always 20 bytes, so the lengths match.
        bytes.copy_from_slice(digest.as_ref());
        Self(bytes)
    }

    /// The raw bytes, as trackers and peers want them.
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Reads 40 hex digits, upper or lower case.
    pub fn from_hex(text: &str) -> Result<Self, ParseInfoHashError> {
        let text = text.as_bytes();
        if text.len() != Self::LEN * 2 {
            return Err(ParseInfoHashError::Length(text.len()));
        }
        let mut bytes = [0; Self::LEN];
        for (byte, [high, low]) in bytes.iter_mut().zip(text.as_chunks().0) {
            let high = hex_digit(*high).ok_or(ParseInfoHashError::Character)?;
            let low = hex_digit(*low).ok_or(ParseInfoHashError::Character)?;
            *byte = high << 4 | low;
        }
        Ok(Self(bytes))
    }

    /// Reads 32 base32 characters (RFC 4648 alphabet `A-Z2-7`, either case).
    ///
    /// 32 characters carry exactly 160 bits, so there is never padding.
    pub fn from_base32(text: &str) -> Result<Self, ParseInfoHashError> {
        let text = text.as_bytes();
        if text.len() != 32 {
            return Err(ParseInfoHashError::Length(text.len()));
        }
        let mut bytes = [0; Self::LEN];
        // Eight characters are five bytes: fill a 40-bit group, then split it.
        let groups: &[[u8; 8]] = text.as_chunks().0;
        for (out, group) in bytes.as_chunks_mut::<5>().0.iter_mut().zip(groups) {
            let mut bits: u64 = 0;
            for &character in group {
                let value = base32_digit(character).ok_or(ParseInfoHashError::Character)?;
                bits = bits << 5 | u64::from(value);
            }
            out.copy_from_slice(&bits.to_be_bytes()[3..]);
        }
        Ok(Self(bytes))
    }
}

fn hex_digit(character: u8) -> Option<u8> {
    match character {
        b'0'..=b'9' => Some(character - b'0'),
        b'a'..=b'f' => Some(character - b'a' + 10),
        b'A'..=b'F' => Some(character - b'A' + 10),
        _ => None,
    }
}

fn base32_digit(character: u8) -> Option<u8> {
    match character {
        b'A'..=b'Z' => Some(character - b'A'),
        b'a'..=b'z' => Some(character - b'a'),
        b'2'..=b'7' => Some(character - b'2' + 26),
        _ => None,
    }
}

impl fmt::Display for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for InfoHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InfoHash({self})")
    }
}

impl FromStr for InfoHash {
    type Err = ParseInfoHashError;

    /// Takes the hex form (40 characters) or the base32 form (32 characters).
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.len() {
            32 => Self::from_base32(text),
            _ => Self::from_hex(text),
        }
    }
}

impl From<[u8; InfoHash::LEN]> for InfoHash {
    fn from(bytes: [u8; InfoHash::LEN]) -> Self {
        Self(bytes)
    }
}

impl AsRef<[u8]> for InfoHash {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Why a string is not an info-hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseInfoHashError {
    /// Neither 40 (hex) nor 32 (base32) characters long; holds the length in bytes.
    Length(usize),
    /// A character outside the alphabet of the encoding.
    Character,
}

impl fmt::Display for ParseInfoHashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length(length) => write!(
                f,
                "an info-hash is 40 hex or 32 base32 characters, not {length}"
            ),
            Self::Character => f.write_str("an info-hash has a character outside its alphabet"),
        }
    }
}

impl std::error::Error for ParseInfoHashError {}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";

    #[test]
    fn sha1_matches_the_published_vectors() {
        assert_eq!(InfoHash::of(b"abc").to_string(), ABC);
        assert_eq!(
            InfoHash::of(b"").to_string(),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
    }

    #[test]
    fn hex_reads_both_cases_and_prints_lower_case() {
        let lower = InfoHash::from_hex(ABC).unwrap();
        let upper = InfoHash::from_hex(&ABC.to_uppercase()).unwrap();
        assert_eq!(lower, upper);
        assert_eq!(upper.to_string(), ABC);
        assert_eq!(format!("{lower:?}"), format!("InfoHash({ABC})"));
    }

    #[test]
    fn hex_rejects_wrong_length_and_wrong_characters() {
        assert_eq!(
            InfoHash::from_hex(&ABC[..39]),
            Err(ParseInfoHashError::Length(39))
        );
        assert_eq!(InfoHash::from_hex(""), Err(ParseInfoHashError::Length(0)));
        let bad = format!("{}g", &ABC[..39]);
        assert_eq!(InfoHash::from_hex(&bad), Err(ParseInfoHashError::Character));
        // 40 bytes, but not 40 characters: must not panic on a char boundary.
        let wide = format!("{}é", &ABC[..38]);
        assert_eq!(wide.len(), 40);
        assert_eq!(
            InfoHash::from_hex(&wide),
            Err(ParseInfoHashError::Character)
        );
    }

    #[test]
    fn base32_reads_a_known_value() {
        // The 20 ASCII bytes "12345678901234567890" in base32.
        let hash = InfoHash::from_base32("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ").unwrap();
        assert_eq!(hash.as_bytes(), b"12345678901234567890");
        let lower = InfoHash::from_base32("gezdgnbvgy3tqojqgezdgnbvgy3tqojq").unwrap();
        assert_eq!(lower, hash);
    }

    #[test]
    fn base32_covers_the_whole_alphabet() {
        assert_eq!(
            InfoHash::from_base32(&"A".repeat(32)).unwrap(),
            InfoHash::new([0; 20])
        );
        assert_eq!(
            InfoHash::from_base32(&"7".repeat(32)).unwrap(),
            InfoHash::new([0xff; 20])
        );
    }

    #[test]
    fn base32_rejects_wrong_length_and_wrong_characters() {
        assert_eq!(
            InfoHash::from_base32(&"A".repeat(31)),
            Err(ParseInfoHashError::Length(31))
        );
        for bad in ['0', '1', '8', '9', '=', '-'] {
            let text = format!("{}{bad}", "A".repeat(31));
            assert_eq!(
                InfoHash::from_base32(&text),
                Err(ParseInfoHashError::Character)
            );
        }
    }

    #[test]
    fn from_str_picks_the_encoding_by_length() {
        let hex: InfoHash = "3132333435363738393031323334353637383930".parse().unwrap();
        let base32: InfoHash = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".parse().unwrap();
        assert_eq!(hex, base32);
        assert_eq!(
            "abc".parse::<InfoHash>(),
            Err(ParseInfoHashError::Length(3))
        );
    }

    #[test]
    fn from_slice_wants_exactly_twenty_bytes() {
        assert!(InfoHash::from_slice(&[7; 20]).is_some());
        assert!(InfoHash::from_slice(&[7; 19]).is_none());
        assert!(InfoHash::from_slice(&[7; 21]).is_none());
    }
}
