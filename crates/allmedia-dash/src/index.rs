//! The segment index of an MP4 file: the `sidx` box (ISO/IEC 14496-12,
//! section 8.16.3), which says where in the file each piece is.

use std::cmp::Ordering;

use crate::addressing::ByteRange;
use crate::error::IndexError;

/// What a `sidx` box says: the pieces of a file, in order.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SegmentIndex {
    /// The pieces. They follow each other in the file without a gap.
    pub references: Vec<IndexReference>,
}

/// One piece of the file.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct IndexReference {
    /// Where it is in the file.
    pub range: ByteRange,
    /// When it starts, in seconds on the media's own clock, which need not
    /// begin at 0.
    pub start: f64,
    /// How many seconds it lasts.
    pub duration: f64,
    /// True when these bytes are not media but another index.
    pub is_index: bool,
}

/// The first bytes of a WebM file's index, the `Cues` element.
const WEBM_CUES: [u8; 4] = [0x1c, 0x53, 0xbb, 0x6b];

/// Reads the segment index from `bytes`, which start at byte `offset` of the
/// file: for a [`SegmentBase`], the bytes of its `index_range` and that
/// range's offset. Boxes before the `sidx` are skipped, and so is what
/// follows it.
///
/// The box counts from its own end, so a wrong `offset` gives wrong ranges.
///
/// ```
/// use allmedia_dash::{ByteRange, read_sidx};
///
/// let mut sidx = Vec::new();
/// sidx.extend(56_u32.to_be_bytes()); // the size of the box
/// sidx.extend(b"sidx");
/// sidx.extend([0; 4]); // version 0, no flags
/// sidx.extend(1_u32.to_be_bytes()); // the track
/// sidx.extend(1000_u32.to_be_bytes()); // ticks in a second
/// sidx.extend([0; 8]); // starts at time 0, right after the box
/// sidx.extend(2_u32.to_be_bytes()); // two references
/// for (size, ticks) in [(5000_u32, 4000_u32), (3000, 2500)] {
///     sidx.extend(size.to_be_bytes());
///     sidx.extend(ticks.to_be_bytes());
///     sidx.extend([0; 4]);
/// }
///
/// let index = read_sidx(&sidx, 800)?;
/// assert_eq!(index.references[0].range, ByteRange { length: 5000, offset: 856 });
/// assert_eq!(index.references[1].range, ByteRange { length: 3000, offset: 5856 });
/// assert_eq!(index.references[1].start, 4.0);
/// assert_eq!(index.references[1].duration, 2.5);
/// # Ok::<(), allmedia_dash::IndexError>(())
/// ```
///
/// # Errors
///
/// See [`IndexError`].
///
/// [`SegmentBase`]: crate::SegmentBase
pub fn read_sidx(bytes: &[u8], offset: u64) -> Result<SegmentIndex, IndexError> {
    if bytes.starts_with(&WEBM_CUES) {
        return Err(IndexError::Webm);
    }
    let mut position = 0;
    loop {
        let mut fields = Fields(&bytes[position..]);
        if fields.0.is_empty() {
            return Err(IndexError::NotFound);
        }
        let short_size = fields.u32()?;
        let kind = fields.u32()?.to_be_bytes();
        let size = match short_size {
            // To the end of the file.
            0 => (bytes.len() - position) as u64,
            1 => fields.u64()?,
            size => u64::from(size),
        };
        let header = bytes.len() - position - fields.0.len();
        let inside = size.checked_sub(header as u64).ok_or(IndexError::Invalid {
            reason: "a box is smaller than its own header",
        })?;
        let end = usize::try_from(inside)
            .ok()
            .filter(|inside| *inside <= fields.0.len())
            .map(|inside| position + header + inside);

        if &kind != b"sidx" {
            match end {
                Some(end) => position = end,
                None => return Err(IndexError::NotFound),
            }
            continue;
        }
        let end = end.ok_or(IndexError::Truncated)?;
        let after = offset.checked_add(end as u64).ok_or(PAST_64_BITS)?;
        return read_box(&bytes[position + header..end], after);
    }
}

const PAST_64_BITS: IndexError = IndexError::Invalid {
    reason: "it runs past what 64 bits can count",
};

/// Reads the inside of a `sidx` box that ends at byte `after` of the file.
fn read_box(inside: &[u8], after: u64) -> Result<SegmentIndex, IndexError> {
    let mut fields = Fields(inside);
    let version = fields.u32()? >> 24;
    let _track = fields.u32()?;
    let timescale = fields.u32()?;
    if timescale == 0 {
        return Err(IndexError::Invalid {
            reason: "the timescale is 0",
        });
    }
    let (mut time, gap) = match version {
        0 => (u64::from(fields.u32()?), u64::from(fields.u32()?)),
        1 => (fields.u64()?, fields.u64()?),
        _ => {
            return Err(IndexError::Invalid {
                reason: "a version that is not known",
            });
        }
    };
    let mut position = after.checked_add(gap).ok_or(PAST_64_BITS)?;
    // The upper half of this field is reserved.
    let count = (fields.u32()? & 0xffff) as usize;
    if count == 0 {
        return Err(IndexError::Invalid {
            reason: "it lists nothing",
        });
    }
    // The size of the box fixes the count. Pieces that are left out would be
    // missing from the end of the file.
    let reason = match fields.0.len().cmp(&(count * 12)) {
        Ordering::Less => Some("it lists more than the box holds"),
        Ordering::Greater => Some("it lists less than the box holds"),
        Ordering::Equal => None,
    };
    if let Some(reason) = reason {
        return Err(IndexError::Invalid { reason });
    }

    let seconds = |ticks: u64| ticks as f64 / f64::from(timescale);
    let mut references = Vec::with_capacity(count);
    for _ in 0..count {
        let kind_and_size = fields.u32()?;
        let ticks = u64::from(fields.u32()?);
        let _access_point = fields.u32()?;
        let length = u64::from(kind_and_size & 0x7fff_ffff);
        if length == 0 {
            return Err(IndexError::Invalid {
                reason: "a piece of no bytes",
            });
        }
        references.push(IndexReference {
            range: ByteRange {
                length,
                offset: position,
            },
            start: seconds(time),
            duration: seconds(ticks),
            is_index: kind_and_size >> 31 == 1,
        });
        position = position.checked_add(length).ok_or(PAST_64_BITS)?;
        time = time.checked_add(ticks).ok_or(PAST_64_BITS)?;
    }
    Ok(SegmentIndex { references })
}

/// Takes big-endian numbers off the front of some bytes.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], IndexError> {
        let (taken, rest) = self.0.split_first_chunk().ok_or(IndexError::Truncated)?;
        self.0 = rest;
        Ok(*taken)
    }

    fn u32(&mut self) -> Result<u32, IndexError> {
        self.take().map(u32::from_be_bytes)
    }

    fn u64(&mut self) -> Result<u64, IndexError> {
        self.take().map(u64::from_be_bytes)
    }
}
