//! Reading raw AAC files: frames of AAC, each behind a header of its own
//! (ADTS), and nothing else but tags.
//!
//! Such a file says neither how long it is nor where it begins, and is often
//! cut out of a stream at any place. So what is in front of the first whole
//! frame is passed over, up to [`LEAD`], and so is the piece of a frame that
//! the file ends in. Between them every frame has to follow the one before.

use std::path::{Path, PathBuf};

use allmedia_media::{AudioCodec, Container, MediaError, StreamDesc, StreamKind};
use cutlass_isobmff::{CodecId, Packet, SampleFormat, Source as _, StreamParams, Timescale};
use cutlass_mpegts::es::adts::{self, Header};

use crate::{
    fault,
    files::Pieces,
    input::{self, Found, Input, Opened, Samples, Step, Stop},
    job::Control,
    tags::Said,
};

/// The samples in one frame.
const SAMPLES: u32 = 1024;

/// The bytes of a header.
const HEADER: usize = 7;

/// How far into the file the first frame may be, after the tags.
const LEAD: u64 = 64 * 1024;

/// So much is read at a time. A frame has less than 8 KiB.
const WINDOW: usize = 64 * 1024;

/// Whether an input is said to be a raw AAC file.
pub(crate) fn is_one(input: &Input) -> bool {
    let mut sound = input
        .streams
        .iter()
        .filter(|stream| stream.kind() == StreamKind::Audio);
    sound
        .next()
        .is_some_and(|stream| stream.container == Some(Container::Aac))
}

/// Opens an input that is a raw AAC file.
pub(crate) fn open<'a>(
    pieces: Pieces<'a>,
    input: &Input,
    control: &Control,
) -> Result<Opened<'a>, Stop> {
    let path = pieces
        .first_path()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut raw = Raw {
        pieces,
        path,
        window: Vec::new(),
        start: 0,
        next: 0,
        header: None,
        time: 0,
    };
    let header = raw.first(control)?;
    let mut wrote = StreamDesc::audio(AudioCodec::Aac);
    let holds = vec![wrote.clone()];
    let channels = adts::channels(header.channel_config)
        .ok_or_else(|| raw.unfit("the channels of its sound are laid out in a way of their own"))?;
    let rate = adts::RATES[usize::from(header.rate_index)];
    let mut params = StreamParams::audio(
        CodecId::Aac,
        Timescale(rate),
        rate,
        channels,
        16,
        SampleFormat::Unknown,
    );
    params.sample_entry = *b"mp4a";
    params.extradata = adts::audio_specific_config(&header).to_vec();
    wrote.language = input::said_language(input, StreamKind::Audio, 0);
    raw.header = Some(header);
    Ok(Opened {
        samples: Box::new(raw),
        movie_timescale: rate,
        tracks: vec![Found {
            params,
            edits: Vec::new(),
            gapless: None,
            look: None,
            wrote,
        }],
        holds,
        said: Said::default(),
    })
}

struct Raw<'a> {
    pieces: Pieces<'a>,
    path: PathBuf,
    /// A part of the file, and where it starts there.
    window: Vec<u8>,
    start: u64,
    /// Where the next frame starts.
    next: u64,
    /// The header of the first frame. The settings in it hold for all.
    header: Option<Header>,
    /// When the next frame plays, in samples.
    time: i64,
}

/// What is at a place in the file.
enum At {
    Frame(Header),
    /// A tag of so many bytes.
    Tag(u64),
    /// The end, or a piece of a frame, or tags that are always the last.
    End,
    /// Nothing of that.
    Other,
}

impl Raw<'_> {
    /// What the file has from `at` on: `len` bytes, or fewer at its end.
    fn bytes(&mut self, at: u64, len: usize, control: &Control) -> Result<&[u8], MediaError> {
        let left = self.pieces.len().saturating_sub(at);
        let len = len.min(usize::try_from(left).unwrap_or(usize::MAX));
        let inside = |raw: &Self| {
            let from = usize::try_from(at.checked_sub(raw.start)?).ok()?;
            let to = from.checked_add(len)?;
            (to <= raw.window.len()).then_some(from..to)
        };
        let range = match inside(self) {
            Some(range) => range,
            None => {
                let size = len
                    .max(WINDOW)
                    .min(usize::try_from(left).unwrap_or(usize::MAX));
                self.window.resize(size, 0);
                self.start = at;
                if let Err(error) = self.pieces.read_exact_at(at, &mut self.window) {
                    self.window.clear();
                    return Err(fault::read_failed(&mut self.pieces, control, 0, &error));
                }
                0..len
            }
        };
        Ok(&self.window[range])
    }

    fn at(&mut self, at: u64, control: &Control) -> Result<At, MediaError> {
        let left = self.pieces.len().saturating_sub(at);
        let head = self.bytes(at, 12, control)?;
        if head.starts_with(b"ID3")
            && let [_, _, _, _, _, flags, size @ ..] = head
            && size.len() >= 4
        {
            // Seven bits a byte. A tag may have a foot as long as its head.
            let size = size[..4]
                .iter()
                .fold(0, |sum, byte| sum << 7 | u64::from(byte & 0x7F));
            let foot = if flags & 0x10 == 0 { 0 } else { 10 };
            return Ok(At::Tag(size + 10 + foot));
        }
        if let Some(header) = adts::header(head) {
            let whole = u64::try_from(header.frame_len).unwrap_or(u64::MAX) <= left;
            return Ok(if whole { At::Frame(header) } else { At::End });
        }
        let is_last = left < HEADER as u64
            || [&b"TAG"[..], b"APETAGEX", b"LYRICSBEGIN"]
                .iter()
                .any(|name| head.starts_with(name));
        Ok(if is_last { At::End } else { At::Other })
    }

    /// Finds the first frame. It is one if another follows, or the end.
    fn first(&mut self, control: &Control) -> Result<Header, MediaError> {
        let mut lead = 0;
        while lead <= LEAD {
            if control.stopped() {
                return Err(MediaError::Cancelled);
            }
            match self.at(self.next, control)? {
                At::Frame(header) => {
                    let end = self.next + u64::try_from(header.frame_len).unwrap_or(u64::MAX);
                    if !matches!(self.at(end, control)?, At::Other) {
                        return Ok(header);
                    }
                }
                At::Tag(size) => {
                    self.next = self.next.saturating_add(size);
                    continue;
                }
                At::End if self.next.saturating_add(HEADER as u64) >= self.pieces.len() => break,
                At::End | At::Other => {}
            }
            self.next += 1;
            lead += 1;
        }
        Err(self.unreadable("it has no frame of AAC near its start"))
    }

    fn unfit(&self, reason: &str) -> MediaError {
        let holds = vec![StreamDesc::audio(AudioCodec::Aac)];
        MediaError::unfit(&self.path, reason, holds)
    }

    fn unreadable(&self, reason: impl Into<String>) -> MediaError {
        MediaError::unreadable(&self.path, reason)
    }
}

impl Samples for Raw<'_> {
    fn next(&mut self, control: &Control) -> Result<Option<Step>, Stop> {
        let header = loop {
            if control.stopped() {
                return Err(MediaError::Cancelled.into());
            }
            match self.at(self.next, control)? {
                At::Frame(header) => break header,
                At::Tag(size) => self.next = self.next.saturating_add(size),
                At::End => return Ok(None),
                At::Other => {
                    let place = self.next;
                    return Err(self
                        .unreadable(format!("it is damaged near byte {place}"))
                        .into());
                }
            }
        };
        let settings = |header: &Header| (header.profile, header.rate_index, header.channel_config);
        if self
            .header
            .is_some_and(|first| settings(&first) != settings(&header))
        {
            return Err(self.unfit("its sound changes its settings part-way").into());
        }
        if header.blocks != 0 {
            let reason = "it has several blocks of sound in one frame, which is not read yet";
            return Err(self.unfit(reason).into());
        }
        let place = self.next;
        let payload = self.bytes(place, header.frame_len, control)?[header.header_len()..].to_vec();
        if payload.is_empty() {
            let reason = format!("it is damaged near byte {place}: a frame has no sound in it");
            return Err(self.unreadable(reason).into());
        }
        self.next += u64::try_from(header.frame_len).unwrap_or(u64::MAX);
        let time = self.time;
        self.time += i64::from(SAMPLES);
        let packet = Packet {
            track_id: 0,
            payload,
            dts: time,
            pts: time,
            duration: SAMPLES,
            timescale: Timescale(adts::RATES[usize::from(header.rate_index)]),
            keyframe: true,
        };
        Ok(Some(Step::Sample { track: 0, packet }))
    }

    fn len(&self) -> u64 {
        self.pieces.len()
    }

    fn path(&self) -> &Path {
        &self.path
    }
}
