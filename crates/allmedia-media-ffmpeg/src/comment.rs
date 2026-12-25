//! A cover as text.
//!
//! Ogg has no place for pictures. By convention a file carries its cover
//! among its tags, as the picture block of FLAC (RFC 9639, 8.8) in Base64,
//! under the name below. ffmpeg reads such a tag as a cover and writes it as
//! it writes any other tag, but does not make one from a picture.

use crate::check::Picture;

/// The tag's name.
pub(crate) const PICTURE: &str = "METADATA_BLOCK_PICTURE";

/// The largest cover that fits: the length of a block has 24 bits, and the
/// fields before the picture need a few bytes of them.
pub(crate) const LARGEST_COVER: u64 = (1 << 24) - 64;

/// The tag's value for this picture.
pub(crate) fn picture(bytes: &[u8], picture: Picture) -> String {
    let mime = match picture {
        Picture::Jpeg => "image/jpeg",
        Picture::Png => "image/png",
    };
    let mut block = Vec::with_capacity(bytes.len() + 64);
    let number = |block: &mut Vec<u8>, n: usize| {
        block.extend(u32::try_from(n).unwrap_or(u32::MAX).to_be_bytes());
    };
    // 3 is the front cover.
    number(&mut block, 3);
    number(&mut block, mime.len());
    block.extend(mime.as_bytes());
    // No description. Then width, height, depth and colors, which are for
    // information only, and have to be zero when they are not known.
    for _ in 0..5 {
        number(&mut block, 0);
    }
    number(&mut block, bytes.len());
    block.extend(bytes);
    base64(&block)
}

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let bits = three
            .iter()
            .chain([&0, &0])
            .take(3)
            .fold(0usize, |bits, byte| bits << 8 | usize::from(*byte));
        for n in 0..4 {
            // Two bytes make three letters, and one makes two.
            out.push(if n <= three.len() {
                char::from(LETTERS[bits >> (18 - 6 * n) & 63])
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_of_the_examples_in_its_rfc() {
        // RFC 4648, section 10.
        for (text, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(text.as_bytes()), encoded);
        }
        assert_eq!(base64(&[0xfb, 0xff, 0xfe]), "+//+");
    }

    #[test]
    fn a_picture_block() {
        let expected = [
            &[0, 0, 0, 3, 0, 0, 0, 9][..],
            b"image/png",
            &[0; 20],
            &[0, 0, 0, 2],
            b"xy",
        ]
        .concat();
        assert_eq!(picture(b"xy", Picture::Png), base64(&expected));
    }
}
