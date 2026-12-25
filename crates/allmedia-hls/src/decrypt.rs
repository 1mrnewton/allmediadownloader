//! Ordinary HLS decryption: AES-128 in CBC mode with PKCS#7 padding, under
//! a key any player downloads (RFC 8216, section 4.3.2.4).

use std::fmt;

use crate::aes::BlockDecrypter;

/// The length of a key and of a block.
const BLOCK: usize = 16;

/// The key of an ordinary AES-128 stream: the 16 bytes its key link serves.
///
/// One key usually covers many segments. Fetch and make it once, and start a
/// [`Decrypter`] from it for each of them.
///
/// Its `Debug` output does not show the key.
#[derive(Clone)]
pub struct AesKey(BlockDecrypter);

impl AesKey {
    /// Reads what the link in [`Aes128::key_uri`] returned.
    ///
    /// ```
    /// use allmedia_hls::{AesKey, KeyError};
    ///
    /// assert!(AesKey::from_response(b"made-up-key-0001").is_ok());
    ///
    /// let page = b"<!DOCTYPE html><title>Please log in</title>";
    /// let error = AesKey::from_response(page).unwrap_err();
    /// assert_eq!(error, KeyError::WebPage { length: 43 });
    /// assert_eq!(
    ///     error.to_string(),
    ///     "the key link returned a web page (43 bytes) instead of the 16 bytes of a key"
    /// );
    /// ```
    ///
    /// # Errors
    ///
    /// [`KeyError`] for anything that is not exactly 16 bytes. A key with a
    /// line break after it, or one written out in hexadecimal, is refused
    /// too: guessing at a key ends in wrong bytes on disk.
    ///
    /// [`Aes128::key_uri`]: crate::Aes128::key_uri
    pub fn from_response(body: &[u8]) -> Result<Self, KeyError> {
        if let Ok(key) = <[u8; BLOCK]>::try_from(body) {
            return Ok(Self::from(key));
        }
        let length = body.len();
        Err(if is_markup(body) {
            KeyError::WebPage { length }
        } else {
            KeyError::WrongLength { length }
        })
    }
}

impl From<[u8; BLOCK]> for AesKey {
    fn from(key: [u8; BLOCK]) -> Self {
        Self(BlockDecrypter::new(key))
    }
}

impl fmt::Debug for AesKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AesKey(..)")
    }
}

/// True for the start of an HTML or XML document. Only used to word an
/// error, so a rough look is enough.
fn is_markup(body: &[u8]) -> bool {
    let body = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    match body.trim_ascii_start() {
        [b'<', next, ..] => next.is_ascii_alphabetic() || matches!(next, b'!' | b'?'),
        _ => false,
    }
}

/// Why the answer of a key link is not a key.
///
/// It never holds the bytes that came, since they can be a key with
/// something added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyError {
    /// An HTML or XML document came: most often a login page, a "not found"
    /// page or a server's error message.
    WebPage {
        /// How many bytes came.
        length: usize,
    },
    /// The answer is not 16 bytes long.
    WrongLength {
        /// How many bytes came.
        length: usize,
    },
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WebPage { length } => write!(
                f,
                "the key link returned a web page ({length} bytes) instead of the 16 bytes of a key"
            ),
            Self::WrongLength { length: 0 } => {
                f.write_str("the key link returned nothing instead of the 16 bytes of a key")
            }
            Self::WrongLength { length } => write!(
                f,
                "the key link returned {length} bytes, but a key is exactly 16 bytes"
            ),
        }
    }
}

impl std::error::Error for KeyError {}

/// What to do with the padding at the end of the data.
///
/// The data is filled up to whole blocks before it is encrypted, with 1 to
/// 16 bytes that each say how many there are (PKCS#7). RFC 8216 requires it,
/// and it always takes off at least one byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Padding {
    /// Padding that is not right is [`DecryptError::BadPadding`].
    ///
    /// This is also the only sign of a wrong key or damaged data that AES
    /// in CBC mode gives, and it catches almost every case.
    #[default]
    Strict,
    /// Right padding is taken off; a last block whose padding is not right
    /// is kept whole, as it is.
    ///
    /// For servers that encrypt segments without padding although the media
    /// is fine. The price: a wrong key goes unnoticed and gives noise, so
    /// check the result some other way. And unpadded media that happens to
    /// end like padding (in a byte `01`, say) loses those bytes, because
    /// nothing tells the two apart.
    KeepInvalid,
}

/// Why data could not be decrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecryptError {
    /// There was no data at all. Even an empty file is 16 bytes long once
    /// it is encrypted.
    Empty,
    /// The data does not end at the end of a block, so it was cut off or is
    /// not encrypted this way.
    PartialBlock {
        /// How many bytes of data there were: not a multiple of 16.
        length: u64,
    },
    /// The padding at the end is not right: the key or the IV is not the
    /// one the data was encrypted with, the data is damaged, or the server
    /// left the padding out (see [`Padding::KeepInvalid`]).
    BadPadding,
}

impl fmt::Display for DecryptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("there is no encrypted data"),
            Self::PartialBlock { length } => write!(
                f,
                "the encrypted data is {length} bytes long, which is not a multiple of 16"
            ),
            Self::BadPadding => f.write_str(
                "the encrypted data does not end in valid padding: \
                 the key does not fit or the data is damaged",
            ),
        }
    }
}

impl std::error::Error for DecryptError {}

/// Decrypts one segment or initialization section, chunk by chunk.
///
/// Start one for each segment and each section: every one of them is
/// encrypted on its own, from its own IV. Feed it the data with
/// [`update`](Self::update) in chunks of any length, then call
/// [`finish`](Self::finish), which checks the end.
///
/// It keeps no more than one block, so a file of any size is decrypted in a
/// fixed amount of memory:
///
/// ```
/// use std::error::Error;
/// use std::io::{Read, Write};
///
/// use allmedia_hls::{AesKey, Decrypter};
///
/// fn decrypt_file(
///     mut encrypted: impl Read,
///     mut clear: impl Write,
///     key: &AesKey,
///     iv: [u8; 16],
/// ) -> Result<(), Box<dyn Error>> {
///     let mut decrypter = Decrypter::new(key, iv);
///     let mut chunk = vec![0; 64 * 1024];
///     let mut plain = Vec::new();
///     loop {
///         let length = encrypted.read(&mut chunk)?;
///         if length == 0 {
///             break;
///         }
///         plain.clear();
///         decrypter.update(&chunk[..length], &mut plain);
///         clear.write_all(&plain)?;
///     }
///     plain.clear();
///     decrypter.finish(&mut plain)?;
///     clear.write_all(&plain)?;
///     Ok(())
/// }
/// # let encrypted = [
/// #     0x07, 0x2b, 0xa0, 0xa0, 0x10, 0x1d, 0x3d, 0x5a, 0x44, 0xc3, 0x1b, 0xd5, 0x0c, 0xa7, 0x60, 0xf1,
/// #     0xcd, 0x16, 0xce, 0x48, 0xe6, 0xe5, 0xcf, 0x22, 0x1e, 0x0a, 0x98, 0xa8, 0x5d, 0x6e, 0x0e, 0xda,
/// #     0x0c, 0x1d, 0xd5, 0x90, 0xd9, 0x82, 0x35, 0x9f, 0x66, 0xa6, 0x1f, 0x56, 0x31, 0x9b, 0xc4, 0x11,
/// # ];
/// # let mut clear = Vec::new();
/// # let key = AesKey::from(*b"made-up-key-0001");
/// # decrypt_file(&encrypted[..], &mut clear, &key, allmedia_hls::default_iv(120))?;
/// # assert_eq!(clear, b"The first segment, in the clear.");
/// # Ok::<(), Box<dyn Error>>(())
/// ```
///
/// What `update` has given out by any moment is never longer than what went
/// in, so the result can also be written over the start of the same file,
/// which is then cut to its new length.
///
/// Its `Debug` output shows neither the key nor any data.
#[derive(Clone)]
pub struct Decrypter {
    key: AesKey,
    padding: Padding,
    /// The encrypted block before the next one, or the IV before the first.
    previous: [u8; BLOCK],
    /// The end of the data so far, not decrypted yet: up to one whole
    /// block, since only `finish` knows which block is the last.
    held: [u8; BLOCK],
    /// How much of `held` is filled. 0 only before the first byte.
    held_length: usize,
    /// How many bytes were fed.
    received: u64,
}

impl Decrypter {
    /// A decrypter for data encrypted with `key` from `iv` on, as
    /// [`Segment::aes128`] and [`Map::aes128`] give it. The padding is
    /// checked: [`Padding::Strict`].
    ///
    /// [`Segment::aes128`]: crate::Segment::aes128
    /// [`Map::aes128`]: crate::Map::aes128
    pub fn new(key: &AesKey, iv: [u8; 16]) -> Self {
        Self::with_padding(key, iv, Padding::Strict)
    }

    /// [`new`](Self::new) with a choice of what to do with the padding.
    pub fn with_padding(key: &AesKey, iv: [u8; 16], padding: Padding) -> Self {
        Self {
            key: key.clone(),
            padding,
            previous: iv,
            held: [0; BLOCK],
            held_length: 0,
            received: 0,
        }
    }

    /// Takes the next chunk of encrypted data and appends to `plain` what
    /// can be decrypted by now. The last block so far is held back, so this
    /// may append nothing.
    ///
    /// Until [`finish`](Self::finish) has said so, nothing tells whether
    /// the key was the right one.
    pub fn update(&mut self, chunk: &[u8], plain: &mut Vec<u8>) {
        self.received += chunk.len() as u64;

        let missing = (BLOCK - self.held_length).min(chunk.len());
        let (head, rest) = chunk.split_at(missing);
        self.held[self.held_length..][..missing].copy_from_slice(head);
        self.held_length += missing;
        if rest.is_empty() {
            return;
        }

        // The held block is whole and more data follows it, so it is not
        // the last one. Of the rest, the last 1 to 16 bytes are held.
        self.decrypt_blocks(&[self.held], plain);
        let (blocks, tail) = rest.split_at((rest.len() - 1) / BLOCK * BLOCK);
        self.decrypt_blocks(blocks.as_chunks().0, plain);
        self.held[..tail.len()].copy_from_slice(tail);
        self.held_length = tail.len();
    }

    /// Ends the data: decrypts the last block, takes the padding off and
    /// appends what is left to `plain`.
    ///
    /// # Errors
    ///
    /// See [`DecryptError`]. Nothing is appended then, and what `update`
    /// gave out before is not to be trusted.
    pub fn finish(mut self, plain: &mut Vec<u8>) -> Result<(), DecryptError> {
        match self.held_length {
            0 => return Err(DecryptError::Empty),
            BLOCK => {}
            _ => {
                return Err(DecryptError::PartialBlock {
                    length: self.received,
                });
            }
        }

        let start = plain.len();
        self.decrypt_blocks(&[self.held], plain);
        match (padding_length(&plain[start..]), self.padding) {
            (Some(length), _) => plain.truncate(plain.len() - length),
            (None, Padding::KeepInvalid) => {}
            (None, Padding::Strict) => {
                plain.truncate(start);
                return Err(DecryptError::BadPadding);
            }
        }
        Ok(())
    }

    /// CBC: each block is decrypted, then combined with the encrypted block
    /// before it.
    fn decrypt_blocks(&mut self, blocks: &[[u8; BLOCK]], plain: &mut Vec<u8>) {
        let start = plain.len();
        plain.resize(start + blocks.len() * BLOCK, 0);
        let output = plain[start..].as_chunks_mut::<BLOCK>().0;
        for (block, output) in blocks.iter().zip(output) {
            let mixed = u128::from_ne_bytes(self.key.0.decrypt(*block));
            *output = (mixed ^ u128::from_ne_bytes(self.previous)).to_ne_bytes();
            self.previous = *block;
        }
    }
}

impl fmt::Debug for Decrypter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decrypter")
            .field("padding", &self.padding)
            .field("received", &self.received)
            .finish_non_exhaustive()
    }
}

/// How many bytes of padding the last block ends in, or `None` when that is
/// not PKCS#7 padding.
fn padding_length(block: &[u8]) -> Option<usize> {
    let last = *block.last()?;
    let length = usize::from(last);
    if length == 0 || length > BLOCK {
        return None;
    }
    let padding = block.iter().rev().take(length);
    padding.clone().all(|byte| *byte == last).then_some(length)
}

/// Decrypts data that is in memory as a whole, such as an initialization
/// section. For a file, use [`Decrypter`].
///
/// ```
/// use allmedia_hls::{AesKey, DecryptError, Padding, decrypt};
///
/// let key = AesKey::from(*b"made-up-key-0001");
/// let error = decrypt(b"cut off", &key, [0; 16], Padding::Strict).unwrap_err();
/// assert_eq!(error, DecryptError::PartialBlock { length: 7 });
/// ```
///
/// # Errors
///
/// See [`DecryptError`].
pub fn decrypt(
    encrypted: &[u8],
    key: &AesKey,
    iv: [u8; 16],
    padding: Padding,
) -> Result<Vec<u8>, DecryptError> {
    let mut plain = Vec::with_capacity(encrypted.len());
    let mut decrypter = Decrypter::with_padding(key, iv, padding);
    decrypter.update(encrypted, &mut plain);
    decrypter.finish(&mut plain)?;
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aes;

    const KEY: [u8; 16] = *b"made-up-key-0001";
    const IV: [u8; 16] = [0x5a; 16];

    /// CBC encryption of whole blocks, adding nothing.
    fn encrypt_blocks(key: [u8; 16], iv: [u8; 16], plain: &[u8]) -> Vec<u8> {
        let (blocks, rest) = plain.as_chunks::<BLOCK>();
        assert!(rest.is_empty());
        let mut previous = iv;
        let mut encrypted = Vec::new();
        for block in blocks {
            let mixed = std::array::from_fn(|index| block[index] ^ previous[index]);
            previous = aes::encrypt(key, mixed);
            encrypted.extend(previous);
        }
        encrypted
    }

    /// `plain` with PKCS#7 padding, encrypted.
    fn encrypt(plain: &[u8]) -> Vec<u8> {
        let length = BLOCK - plain.len() % BLOCK;
        let mut padded = plain.to_vec();
        padded.resize(plain.len() + length, length as u8);
        encrypt_blocks(KEY, IV, &padded)
    }

    /// Bytes that look like nothing in particular, the same on every run.
    fn noise(length: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        };
        std::iter::repeat_with(next).take(length).collect()
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn sp_800_38a_f_2_1_and_f_2_2() {
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let plain = hex(concat!(
            "6bc1bee22e409f96e93d7e117393172a",
            "ae2d8a571e03ac9c9eb76fac45af8e51",
            "30c81c46a35ce411e5fbc1191a0a52ef",
            "f69f2445df4f9b17ad2b417be66c3710",
        ));
        let encrypted = hex(concat!(
            "7649abac8119b246cee98e9b12e9197d",
            "5086cb9b507219ee95db113a917678b2",
            "73bed6b8e3c1743b7116e69e22229516",
            "3ff1caa1681fac09120eca307586e1a7",
        ));
        assert_eq!(encrypt_blocks(key, iv, &plain), encrypted);
        // The vectors have no padding.
        let decrypted = decrypt(&encrypted, &AesKey::from(key), iv, Padding::KeepInvalid);
        assert_eq!(decrypted, Ok(plain));
    }

    #[test]
    fn every_length_comes_back_as_it_was() {
        for length in 0..=65 {
            let plain = noise(length);
            let encrypted = encrypt(&plain);
            assert_eq!(encrypted.len(), length / 16 * 16 + 16);
            for padding in [Padding::Strict, Padding::KeepInvalid] {
                let decrypted = decrypt(&encrypted, &AesKey::from(KEY), IV, padding);
                assert_eq!(decrypted.as_ref(), Ok(&plain), "{length} {padding:?}");
            }
        }
    }

    /// Feeds `encrypted` in chunks of the lengths `next` names.
    fn in_chunks(encrypted: &[u8], mut next: impl FnMut() -> usize) -> Vec<u8> {
        let mut decrypter = Decrypter::new(&AesKey::from(KEY), IV);
        let mut plain = Vec::new();
        let mut rest = encrypted;
        let mut fed = 0;
        while !rest.is_empty() {
            let (chunk, after) = rest.split_at(next().min(rest.len()));
            decrypter.update(chunk, &mut plain);
            rest = after;
            fed += chunk.len();
            // All but the last block, which may be padding.
            assert_eq!(plain.len(), fed.saturating_sub(1) / 16 * 16);
        }
        decrypter.finish(&mut plain).unwrap();
        plain
    }

    #[test]
    fn the_result_does_not_depend_on_the_chunks() {
        let plain = noise(1_000_003);
        let encrypted = encrypt(&plain);
        assert!(in_chunks(&encrypted, || encrypted.len()) == plain);
        assert!(in_chunks(&encrypted, || 1) == plain);
        for size in [15, 16, 17, 4096] {
            assert!(in_chunks(&encrypted, || size) == plain, "{size}");
        }

        // From empty chunks to ones of many blocks.
        let mut sizes = noise(100_000).into_iter();
        let random = || usize::from(sizes.next().unwrap()) * 3 % 700;
        assert!(in_chunks(&encrypted, random) == plain);
    }

    #[test]
    fn output_is_appended_to_what_is_there() {
        let mut plain = b"before ".to_vec();
        let mut decrypter = Decrypter::new(&AesKey::from(KEY), IV);
        decrypter.update(&encrypt(b"and after"), &mut plain);
        decrypter.finish(&mut plain).unwrap();
        assert_eq!(plain, b"before and after");
    }

    #[test]
    fn no_data_is_an_error_of_its_own() {
        let key = AesKey::from(KEY);
        for padding in [Padding::Strict, Padding::KeepInvalid] {
            assert_eq!(decrypt(&[], &key, IV, padding), Err(DecryptError::Empty));
        }
    }

    #[test]
    fn a_length_that_is_no_multiple_of_16_is_an_error_of_its_own() {
        let key = AesKey::from(KEY);
        let encrypted = encrypt(&noise(40));
        for length in [1, 15, 17, 47] {
            for padding in [Padding::Strict, Padding::KeepInvalid] {
                assert_eq!(
                    decrypt(&encrypted[..length], &key, IV, padding),
                    Err(DecryptError::PartialBlock {
                        length: length as u64
                    })
                );
            }
        }
    }

    /// Last blocks that are not PKCS#7 padding.
    const NOT_PADDING: [[u8; 16]; 4] = [
        // No padding of zero bytes, and none longer than a block.
        [0; 16],
        [17; 16],
        // The last byte promises more than is there.
        [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2],
        [
            9, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16,
        ],
    ];

    #[test]
    fn bad_padding_is_refused_and_nothing_of_the_block_is_given_out() {
        for last in NOT_PADDING {
            let encrypted = encrypt_blocks(KEY, IV, &[[7; 16], last].concat());
            let mut plain = Vec::new();
            let mut decrypter = Decrypter::new(&AesKey::from(KEY), IV);
            decrypter.update(&encrypted, &mut plain);
            assert_eq!(decrypter.finish(&mut plain), Err(DecryptError::BadPadding));
            assert_eq!(plain, [7; 16]);
        }
    }

    #[test]
    fn the_lenient_choice_keeps_the_last_block_unchanged() {
        for last in NOT_PADDING {
            let data = [[7; 16], last].concat();
            let encrypted = encrypt_blocks(KEY, IV, &data);
            let decrypted = decrypt(&encrypted, &AesKey::from(KEY), IV, Padding::KeepInvalid);
            assert_eq!(decrypted, Ok(data));
        }
    }

    #[test]
    fn a_wrong_key_shows_in_the_padding() {
        let encrypted = encrypt(&noise(100));
        let key = AesKey::from(*b"made-up-key-0002");
        assert_eq!(
            decrypt(&encrypted, &key, IV, Padding::Strict),
            Err(DecryptError::BadPadding)
        );
    }

    #[test]
    fn only_16_bytes_are_a_key() {
        assert!(AesKey::from_response(&KEY).is_ok());
        // Also when they look like the start of a page.
        assert!(AesKey::from_response(b"<html><head></he").is_ok());

        let refused = |body: &[u8]| AesKey::from_response(body).unwrap_err();
        for length in [0, 15, 17, 32] {
            assert_eq!(refused(&noise(length)), KeyError::WrongLength { length });
        }
        assert_eq!(
            refused(&[]).to_string(),
            "the key link returned nothing instead of the 16 bytes of a key"
        );
        assert_eq!(
            refused(&[1; 15]).to_string(),
            "the key link returned 15 bytes, but a key is exactly 16 bytes"
        );
    }

    #[test]
    fn a_page_in_place_of_a_key_is_called_one() {
        for page in [
            "<!DOCTYPE html><html><body>Not found</body></html>",
            "\u{feff}\r\n  <html>",
            "<?xml version=\"1.0\"?><Error><Code>AccessDenied</Code></Error>",
        ] {
            let length = page.len();
            assert_eq!(
                AesKey::from_response(page.as_bytes()).unwrap_err(),
                KeyError::WebPage { length }
            );
        }
    }

    #[test]
    fn debug_output_shows_no_key_and_no_data() {
        let key = AesKey::from(KEY);
        assert_eq!(format!("{key:?}"), "AesKey(..)");
        assert_eq!(format!("{key:#?}"), "AesKey(..)");

        let mut decrypter = Decrypter::new(&key, IV);
        decrypter.update(&[0xab; 20], &mut Vec::new());
        assert_eq!(
            format!("{decrypter:?}"),
            "Decrypter { padding: Strict, received: 20, .. }"
        );
    }
}
