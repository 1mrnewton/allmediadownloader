use std::{
    fmt,
    fs::File,
    io::{self, Read},
    path::Path,
    str::FromStr,
};

use ring::digest::{Context, SHA256};

/// A SHA-256 sum. Written as 64 hexadecimal digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256([u8; 32]);

impl Sha256 {
    /// The length and the sum of a file. Reads all of it, and blocks for that
    /// long.
    pub fn of_file(path: impl AsRef<Path>) -> io::Result<(u64, Self)> {
        let mut hasher = Hasher::new();
        let len = hasher.read(&mut File::open(path)?)?;
        Ok((len, hasher.finish()))
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256({self})")
    }
}

impl FromStr for Sha256 {
    type Err = BadSha256;

    fn from_str(text: &str) -> Result<Self, BadSha256> {
        let digit = |c: u8| char::from(c).to_digit(16).ok_or(BadSha256);
        let mut sum = [0; 32];
        if text.len() != 2 * sum.len() {
            return Err(BadSha256);
        }
        let (pairs, _) = text.as_bytes().as_chunks();
        for (byte, [high, low]) in sum.iter_mut().zip(pairs) {
            *byte = (digit(*high)? << 4 | digit(*low)?) as u8;
        }
        Ok(Self(sum))
    }
}

/// The text is not a SHA-256 sum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadSha256;

impl fmt::Display for BadSha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a SHA-256 sum, which is 64 hexadecimal digits")
    }
}

impl std::error::Error for BadSha256 {}

/// Makes a sum of bytes that arrive one after the other.
#[derive(Clone)]
pub(crate) struct Hasher(Context);

impl Hasher {
    pub(crate) fn new() -> Self {
        Self(Context::new(&SHA256))
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// Takes in all that `from` still has. Returns how many bytes that was.
    pub(crate) fn read(&mut self, from: &mut impl Read) -> io::Result<u64> {
        let mut buffer = vec![0; 256 * 1024];
        let mut len = 0;
        loop {
            match from.read(&mut buffer) {
                Ok(0) => return Ok(len),
                Ok(n) => {
                    self.update(&buffer[..n]);
                    len += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    pub(crate) fn finish(self) -> Sha256 {
        let mut sum = [0; 32];
        sum.copy_from_slice(self.0.finish().as_ref());
        Sha256(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example of FIPS 180-2, appendix B.1.
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn a_sum_is_made_in_pieces_and_read_as_it_is_written() {
        let mut hasher = Hasher::new();
        hasher.update(b"a");
        assert_eq!(hasher.read(&mut &b"bc"[..]).unwrap(), 2);
        let sum = hasher.finish();
        assert_eq!(sum.to_string(), ABC);
        assert_eq!(ABC.parse(), Ok(sum));
        assert_eq!(ABC.to_uppercase().parse(), Ok(sum));
    }

    #[test]
    fn other_text_is_no_sum() {
        for text in [
            "",
            "abc",
            &ABC[1..],
            &format!("{ABC}0"),
            &"g".repeat(64),
            &"é".repeat(32),
        ] {
            assert_eq!(text.parse::<Sha256>(), Err(BadSha256), "{text}");
        }
    }
}
