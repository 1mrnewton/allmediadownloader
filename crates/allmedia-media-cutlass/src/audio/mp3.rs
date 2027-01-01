//! An MP3 file that is wanted as MP3: it is copied byte for byte, with its
//! tags and its own word on its length.
//!
//! Every frame of it is looked at before anything is written, so that what is
//! no MP3, or was cut short, does not pass for one.

use std::{
    cell::RefCell,
    io::{self, Read, Seek, SeekFrom, Write as _},
    rc::Rc,
};

use allmedia_media::{AudioCodec, MediaError, StreamDesc};
use cutlass_isobmff::Source as _;
use cutlass_mp3::header::FrameHeader;
use cutlass_mp3_container::{ContainerError, Demux as _, Mp3Demux, id3v2_tag_bytes};

use super::{Job, keep, unwritten};
use crate::{
    files::{Pieces, Scratch, Sink, Watch, WriteFault},
    job::Control,
};

/// How many frames may be missing from the number a file has of its own. Not
/// every encoder counts the same ones.
const SLACK: u64 = 2;

/// So much is copied at a time.
const BLOCK: usize = 64 * 1024;

pub(super) fn copy(job: &Job, watch: &Watch<'_>) -> Result<StreamDesc, MediaError> {
    let control = watch.control;
    let mut pieces = Pieces::open(&job.input.paths, watch)?;
    let len = pieces.len();
    // It is read twice.
    watch.expect(len.saturating_mul(2));
    pieces = check(pieces, control)?;

    let out = &job.out.path;
    let (scratch, file) = Scratch::beside(out)?;
    let fault = WriteFault::default();
    let mut sink = Sink::new(file, Rc::clone(&fault));
    let mut block = vec![0; BLOCK];
    let mut at = 0;
    while at < len {
        let here = usize::try_from(len - at).unwrap_or(BLOCK).min(BLOCK);
        pieces
            .read_exact_at(at, &mut block[..here])
            .map_err(|error| crate::fault::read_failed(&mut pieces, control, 0, &error))?;
        sink.write_all(&block[..here])
            .map_err(|error| unwritten(&fault, out, control, error.to_string()))?;
        at += u64::try_from(here).unwrap_or(u64::MAX);
    }
    drop(pieces);
    keep(scratch, sink, out, control)?;
    Ok(StreamDesc::audio(AudioCodec::Mp3).in_container(job.out.container))
}

/// Goes through every frame of the file.
pub(crate) fn check<'a>(pieces: Pieces<'a>, control: &Control) -> Result<Pieces<'a>, MediaError> {
    let path = pieces.first_path().map(ToOwned::to_owned);
    let path = path.unwrap_or_default();
    let pieces = RefCell::new(pieces);
    let failed = |error: &ContainerError| {
        if control.stopped() {
            return MediaError::Cancelled;
        }
        if let Some((path, system)) = pieces.borrow_mut().take_fault() {
            return MediaError::input(path, &system);
        }
        match error {
            ContainerError::Unsupported { what } => MediaError::unfit(
                &path,
                format!("it is MPEG audio of a kind that is not read here: {what}"),
                Vec::new(),
            ),
            ContainerError::NoFrames | ContainerError::Malformed { what: "sync" } => {
                MediaError::unreadable(&path, "it is not MP3, or it is damaged")
            }
            error => MediaError::unreadable(&path, format!("it is damaged: {error}")),
        }
    };

    let reader = Reader {
        pieces: &pieces,
        at: 0,
    };
    let mut demux = Mp3Demux::open(reader).map_err(|error| failed(&error))?;
    let mut frames = 0;
    loop {
        if control.stopped() {
            return Err(MediaError::Cancelled);
        }
        match demux.next_packet() {
            Ok(Some(_)) => frames += 1,
            Ok(None) => break,
            // The piece of a frame at the very end, which many files have.
            Err(ContainerError::Truncated { .. }) if frames > 0 => break,
            Err(error) => return Err(failed(&error)),
        }
    }
    if frames == 0 {
        return Err(failed(&ContainerError::NoFrames));
    }
    drop(demux);
    let mut pieces = pieces.into_inner();
    let promised = promised(&mut pieces).unwrap_or(0);
    if frames + SLACK < u64::from(promised) {
        return Err(MediaError::unreadable(
            &path,
            format!("it is cut short: it has {frames} frames and should have {promised}"),
        ));
    }
    Ok(pieces)
}

/// How many frames the file says it has, in the frame that some encoders put
/// first for that.
///
/// The reader above passes that on only where it fits the size of the file,
/// and here it is wanted most when it doesn't.
fn promised(pieces: &mut Pieces<'_>) -> Option<u32> {
    let mut at = 0;
    let mut head = [0; 10];
    while pieces.peek(at, &mut head).is_ok()
        && let Ok(Some(tag)) = id3v2_tag_bytes(&head)
    {
        at = at.saturating_add(tag);
    }
    let mut start = [0; 4];
    pieces.peek(at, &mut start).ok()?;
    let header = FrameHeader::parse(start).ok()?;
    let words = at + 4 + u64::try_from(header.side_info_bytes()).ok()?;
    // A name, what of the following there is, and the number of frames.
    let mut words_there = [0; 12];
    pieces.peek(words, &mut words_there).ok()?;
    let (name, rest) = words_there.split_at(4);
    let has_number = matches!(name, b"Xing" | b"Info") && rest[3] & 1 == 1;
    has_number.then(|| u32::from_be_bytes([rest[4], rest[5], rest[6], rest[7]]))
}

/// The input as the MP3 reader wants it.
struct Reader<'p, 'a> {
    pieces: &'p RefCell<Pieces<'a>>,
    at: u64,
}

impl Read for Reader<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut pieces = self.pieces.borrow_mut();
        let left = pieces.len().saturating_sub(self.at);
        let here = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        if here == 0 {
            return Ok(0);
        }
        // What the system said stays with the pieces.
        pieces
            .read_exact_at(self.at, &mut buf[..here])
            .map_err(|error| io::Error::other(error.to_string()))?;
        self.at += u64::try_from(here).unwrap_or(0);
        Ok(here)
    }
}

impl Seek for Reader<'_, '_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.pieces.borrow().len().checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.at)
    }
}
