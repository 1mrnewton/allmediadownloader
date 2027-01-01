//! The boxes an MP4 is made of, one by one.
//!
//! What is read with this may come from anybody, and a description of 64 MB can
//! hold eight million empty boxes. So nothing is collected here: whoever asks
//! goes through them and keeps what it needs.

use crate::heads::number;

/// A box inside another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Part<'a> {
    pub(crate) kind: [u8; 4],
    /// Where it starts in the bytes it was found in.
    pub(crate) at: usize,
    /// All of it, with its size and its kind.
    pub(crate) whole: &'a [u8],
    pub(crate) contents: &'a [u8],
}

/// A box that does not end inside the one it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Broken;

/// The boxes in the contents of another. Nothing comes after a broken one.
pub(crate) struct Boxes<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Boxes<'a> {
    pub(crate) fn of(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn part(&self) -> Option<Part<'a>> {
        let rest = self.bytes.get(self.at..)?;
        let (start, size) = match u32::from_be_bytes(number(rest, 0)?) {
            0 => (8, rest.len()),
            1 => {
                let size = u64::from_be_bytes(number(rest, 8)?);
                (16, usize::try_from(size).ok()?)
            }
            size => (8, usize::try_from(size).ok()?),
        };
        let whole = rest.get(..size)?;
        Some(Part {
            kind: number(rest, 4)?,
            at: self.at,
            whole,
            contents: whole.get(start..)?,
        })
    }
}

impl<'a> Iterator for Boxes<'a> {
    type Item = Result<Part<'a>, Broken>;

    fn next(&mut self) -> Option<Self::Item> {
        // A rest that is too short for a header is padding, and so are zeros.
        let header = self.bytes.get(self.at..self.at + 8)?;
        if header == [0; 8] {
            return None;
        }
        let part = self.part();
        self.at = part.map_or(self.bytes.len(), |part| part.at + part.whole.len());
        Some(part.ok_or(Broken))
    }
}

impl Part<'_> {
    /// Puts it behind others. One without a size, which goes up to the end of
    /// the box it is in, gets one: more may follow it now.
    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        if self.whole.starts_with(&[0; 4]) {
            out.extend(boxed(&self.kind, self.contents));
        } else {
            out.extend(self.whole);
        }
    }
}

/// A box with these contents, which are below four gigabytes.
pub(crate) fn boxed(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    let size = u32::try_from(contents.len() + 8).unwrap_or(u32::MAX);
    [&size.to_be_bytes(), &kind[..], contents].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(bytes: &[u8]) -> Vec<Result<([u8; 4], usize), Broken>> {
        let parts = Boxes::of(bytes).take(10);
        parts
            .map(|part| part.map(|part| (part.kind, part.contents.len())))
            .collect()
    }

    #[test]
    fn boxes_come_in_order_with_what_is_in_them() {
        let long = [&[0, 0, 0, 1][..], b"long", &18u64.to_be_bytes(), b"ab"].concat();
        let last = [&[0; 4][..], b"rest", b"abc"].concat();
        let bytes = [boxed(b"free", b""), long, last].concat();
        assert_eq!(
            kinds(&bytes),
            [Ok((*b"free", 0)), Ok((*b"long", 2)), Ok((*b"rest", 3))]
        );
        // Four zeros end a list in QuickTime.
        let padded = [boxed(b"name", b"x"), vec![0; 4]].concat();
        assert_eq!(kinds(&padded), [Ok((*b"name", 1))]);
        assert_eq!(kinds(b""), []);
        let padded = [boxed(b"name", b"x"), vec![0; 40]].concat();
        assert_eq!(kinds(&padded), [Ok((*b"name", 1))]);
        // What has no size gets one before more follows it.
        let mut out = Vec::new();
        for part in Boxes::of(&bytes) {
            part.expect("whole").put(&mut out);
        }
        out.extend(boxed(b"more", b""));
        assert_eq!(kinds(&out)[2..], [Ok((*b"rest", 3)), Ok((*b"more", 0))]);
    }

    #[test]
    fn a_broken_box_is_the_last() {
        let good = boxed(b"good", b"");
        for broken in [
            // Longer than there is, shorter than its own header, and a size
            // in eight bytes that is missing, too small or beyond all bounds.
            [&[0, 0, 0, 9][..], b"over"].concat(),
            [&[0, 0, 0, 7][..], b"tiny"].concat(),
            [&[0, 0, 0, 1][..], b"none"].concat(),
            [&[0, 0, 0, 1][..], b"less", &15u64.to_be_bytes()].concat(),
            [&[0, 0, 0, 1][..], b"huge", &u64::MAX.to_be_bytes()].concat(),
        ] {
            let bytes = [&good[..], &broken].concat();
            assert_eq!(kinds(&bytes), [Ok((*b"good", 0)), Err(Broken)]);
        }
    }
}
