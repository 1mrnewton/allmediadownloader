//! AAC sound out of a transport stream.
//!
//! It comes in ADTS frames: every packet of sound has a header of its own
//! that says how it is to be decoded. An MP4 says that once for the track, so
//! the headers are taken off here, and a sound whose headers come to say
//! something else can't be copied.
//!
//! HE-AAC says in its headers what the plain AAC inside it is, with half the
//! sample rate, and the rest inside the sound itself, where decoders look
//! for it. The copy keeps it that way: the frames are the same, and the
//! track is described as the headers describe it.
//!
//! # Times
//!
//! The track counts in samples, 1024 to a frame. The stream's own times are
//! rounded, by some writers to a whole millisecond, so a frame follows on
//! exactly from the one before as long as the stream's time for it agrees
//! within [`AGREES_MS`]. When it does not, the stream's time counts.

use cutlass_isobmff::{CodecId, Packet, SampleFormat, StreamParams, Timescale};
use cutlass_mpegts::es::{Pes, adts};

use super::Frame;

/// The samples in one frame.
const SAMPLES: u32 = 1024;

/// How far the stream's time for a frame may be from where the last one
/// ended to be the same, in milliseconds.
const AGREES_MS: i64 = 2;

/// So many frames in a row with other settings are a change and no damage.
const CHANGED: u32 = 3;

/// The shortest header of a frame, and the part of it that has to be there
/// to tell a frame from anything else.
const HEADER: usize = 7;

/// How the sound is to be decoded, as the frames' headers have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Settings {
    header: adts::Header,
    rate: u32,
    channels: u16,
}

impl Settings {
    /// Reads the settings of a frame, with what differs between two frames
    /// of the same sound left out. A frame that can't be stored as one
    /// sample, or not without more than its header says, is an error.
    fn of(header: &adts::Header) -> Result<Self, String> {
        let Some(channels) = adts::channels(header.channel_config) else {
            return Err(
                "its AAC audio says inside the sound which channels it has, which can't be copied yet"
                    .into(),
            );
        };
        if header.blocks > 0 {
            return Err(
                "its AAC audio has several blocks in one frame, which can't be copied yet".into(),
            );
        }
        Ok(Self {
            header: alike(header),
            rate: adts::RATES[usize::from(header.rate_index)],
            channels,
        })
    }

    pub(crate) fn params(&self) -> StreamParams {
        let mut params = StreamParams::audio(
            CodecId::Aac,
            Timescale(self.rate),
            self.rate,
            self.channels,
            16,
            SampleFormat::Unknown,
        );
        params.sample_entry = *b"mp4a";
        params.extradata = adts::audio_specific_config(&self.header).to_vec();
        params
    }

    fn words(&self) -> String {
        let profile = match self.header.profile {
            0 => "AAC Main",
            1 => "AAC-LC",
            2 => "AAC SSR",
            _ => "AAC LTP",
        };
        let channels = match self.channels {
            1 => "mono".to_owned(),
            2 => "stereo".to_owned(),
            many => format!("{many} channels"),
        };
        format!("{profile}, {} Hz, {}", self.rate, channels)
    }
}

#[derive(Default)]
pub(crate) struct Sound {
    settings: Option<Settings>,
    /// The start of a frame whose end is in a later packet, the file that
    /// start was in, and its time if it has one of its own.
    carry: Vec<u8>,
    carried_file: usize,
    carried_time: Option<i64>,
    /// When the next frame is due, in samples, if it follows on.
    due: Option<i64>,
    /// How many frames had the settings, as far as that matters: a few of
    /// them are proof.
    proof: u32,
    /// The last header with other settings, and how many had them in a row.
    other: Option<(adts::Header, u32)>,
}

impl Sound {
    pub(crate) fn new(settings: Option<Settings>) -> Self {
        Self {
            settings,
            proof: if settings.is_some() { CHANGED } else { 0 },
            ..Self::default()
        }
    }

    pub(crate) fn settings(&self) -> Option<Settings> {
        self.settings
    }

    /// Whether the settings are known for certain.
    pub(crate) fn is_sure(&self) -> bool {
        self.proof >= CHANGED
    }

    /// The bytes that are held.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.carry.len()
    }

    /// How long the frames last that start in a PES packet, in ticks of the
    /// stream's clock, as far as its settings are known. Before anything is,
    /// they are those of the first frame that another one, or the end, follows.
    pub(crate) fn lasts(&self, payload: &[u8]) -> Option<i64> {
        let settings = self.settings.or_else(|| first(payload))?;
        let rate = i64::from(settings.rate);
        let like = |at: usize| {
            let header = payload.get(at..).and_then(adts::header);
            header.filter(|header| alike(header) == settings.header)
        };
        // The first that another one, or the end, follows.
        let mut at = 0;
        loop {
            at = next(payload, at);
            let end = at + like(at).map_or(0, |header| header.frame_len);
            if at >= payload.len() || end > at && (end >= payload.len() || like(end).is_some()) {
                break;
            }
            at += 1;
        }
        let mut frames = 0;
        while let Some(header) = like(at) {
            frames += 1;
            at += header.frame_len;
        }
        // The next may start so near the end that its header is cut.
        frames += i64::from(at < payload.len());
        Some(frames * i64::from(SAMPLES) * 90_000 / rate)
    }

    /// Gives up a frame whose end is not coming.
    pub(crate) fn cut(&mut self) {
        self.carry.clear();
    }

    /// Takes the contents of the next PES packet, whose `position` is the
    /// number of its file, and adds the frames that are complete to `out`.
    pub(crate) fn push(&mut self, pes: Pes, out: &mut Vec<Frame>) -> Result<(), String> {
        if starts_frame(&pes.payload, self.settings) {
            // What was carried is a frame whose end is missing.
            self.carry.clear();
        }
        let file = usize::try_from(pes.position).unwrap_or(usize::MAX);
        let carried = self.carry.len();
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(&pes.payload);
        // The time in a PES packet is that of the first frame that starts
        // in it.
        let mut time = pes.pts;
        let mut at = 0;
        // Whether a frame ended where the next is looked for.
        let mut follows = false;
        while let Some(left) = data.get(at..).filter(|left| left.len() >= HEADER) {
            let frame = adts::header(left)
                .map(|header| (header, at + header.frame_len))
                .filter(|(header, end)| {
                    // Two bytes are little to know a frame by. The one after
                    // it says that it was one.
                    match data.get(*end..) {
                        Some([]) => true,
                        None => !self.is_sure() || self.is_like(header),
                        Some(&[byte]) => byte == 0xFF,
                        Some(&[a, b, ..]) => (a == 0xFF && b & 0xF6 == 0xF0) || follows,
                    }
                });
            let Some((header, end)) = frame else {
                follows = false;
                // The end of a frame that was started before is not here.
                at = if at < carried {
                    carried
                } else {
                    next(&data, at + 1)
                };
                continue;
            };
            if end > data.len() {
                break;
            }
            let file = if at < carried {
                self.carried_file
            } else {
                file
            };
            let time = if at < carried {
                self.carried_time.take()
            } else {
                time.take()
            };
            self.frame(header, &data[at..end], time, file, out)?;
            follows = at >= carried;
            at = end;
        }
        data.drain(..at.min(data.len()));
        if !data.is_empty() {
            if at >= carried {
                self.carried_file = file;
                self.carried_time = time;
            }
            self.carry = data;
        }
        Ok(())
    }

    /// Whether a header has the settings that are known.
    fn is_like(&self, header: &adts::Header) -> bool {
        self.settings
            .is_some_and(|known| known.header == alike(header))
    }

    fn frame(
        &mut self,
        header: adts::Header,
        bytes: &[u8],
        time: Option<i64>,
        file: usize,
        out: &mut Vec<Frame>,
    ) -> Result<(), String> {
        let known = match self.settings {
            Some(known) => known,
            None => *self.settings.insert(Settings::of(&header)?),
        };
        if !self.is_like(&header) {
            let before = match self.other {
                Some((other, times)) if other == alike(&header) => times,
                _ => 0,
            };
            self.other = Some((alike(&header), before + 1));
            // One frame that says something else is damaged, and is left
            // out. Its time passes.
            self.due = self.due.map(|due| due.saturating_add(i64::from(SAMPLES)));
            if before + 1 >= CHANGED {
                let settings = Settings::of(&header)?;
                if self.is_sure() {
                    return Err(format!(
                        "its audio changes part-way from {} to {}, which one MP4 track can't hold",
                        known.words(),
                        settings.words()
                    ));
                }
                // The damaged ones were those that came first.
                self.settings = Some(settings);
                self.proof = CHANGED;
            }
            return Ok(());
        }
        self.proof = (self.proof + 1).min(CHANGED);
        self.other = None;

        let rate = i64::from(known.rate);
        let given = time.map(|time| rescale(time, rate));
        let starts = match (given, self.due) {
            (Some(given), Some(due)) if (given - due).abs() * 1000 <= AGREES_MS * rate => due,
            (Some(given), _) => given,
            (None, Some(due)) => due,
            // Nothing has said yet what time it is.
            (None, None) => return Ok(()),
        };
        self.due = Some(starts.saturating_add(i64::from(SAMPLES)));
        let payload = bytes.get(header.header_len()..).unwrap_or_default();
        if payload.is_empty() {
            return Ok(());
        }
        out.push(Frame {
            file,
            packet: Packet {
                track_id: 0,
                payload: payload.to_vec(),
                dts: starts,
                pts: starts,
                duration: SAMPLES,
                timescale: Timescale(known.rate),
                keyframe: true,
            },
        });
        Ok(())
    }
}

/// What a header says about the sound and not about its own frame.
fn alike(header: &adts::Header) -> adts::Header {
    adts::Header {
        frame_len: 0,
        protection_absent: true,
        ..*header
    }
}

/// The settings of the first frame in a PES packet.
fn first(payload: &[u8]) -> Option<Settings> {
    let mut at = next(payload, 0);
    while at < payload.len() {
        let settings = adts::header(&payload[at..]).and_then(|header| {
            let settings = Settings::of(&header).ok()?;
            let rest = payload.get(at + header.frame_len..)?;
            let is_one = rest.is_empty()
                || adts::header(rest).is_some_and(|next| alike(&next) == settings.header);
            is_one.then_some(settings)
        });
        if settings.is_some() {
            return settings;
        }
        at = next(payload, at + 1);
    }
    None
}

/// Whether the first thing in a PES packet is a whole frame of this sound,
/// and the end of the packet or another frame comes after it.
fn starts_frame(payload: &[u8], settings: Option<Settings>) -> bool {
    let (Some(header), Some(settings)) = (adts::header(payload), settings) else {
        return false;
    };
    alike(&header) == settings.header
        && match payload.get(header.frame_len..) {
            Some([]) => true,
            Some(rest) => matches!(rest, [0xFF, b, ..] if b & 0xF6 == 0xF0),
            None => false,
        }
}

/// The next place at or after `at` where a frame may start.
fn next(data: &[u8], at: usize) -> usize {
    data.get(at..)
        .and_then(|rest| rest.iter().position(|byte| *byte == 0xFF))
        .map_or(data.len(), |offset| at + offset)
}

/// A time in ticks of the stream's clock, 90 000 a second, in samples.
fn rescale(time: i64, rate: i64) -> i64 {
    let samples = (i128::from(time) * i128::from(rate) + 45_000).div_euclid(90_000);
    i64::try_from(samples).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame at 48 kHz in stereo whose sound is `len` bytes of `fill`.
    fn frame(fill: u8, len: usize) -> Vec<u8> {
        with(3, 2, fill, len)
    }

    fn with(rate_index: u8, channels: u8, fill: u8, len: usize) -> Vec<u8> {
        let size = u16::try_from(len + 7).expect("short");
        let mut bytes = vec![
            0xFF,
            0xF1,
            0x40 | (rate_index << 2) | (channels >> 2),
            (channels << 6) | (size >> 11) as u8,
            (size >> 3) as u8,
            ((size << 5) as u8) | 0x1F,
            0xFC,
        ];
        bytes.extend(vec![fill; len]);
        bytes
    }

    fn pes(payload: &[u8], pts: Option<i64>, file: u64) -> Pes {
        Pes {
            payload: payload.to_vec(),
            pts,
            dts: pts,
            position: file,
        }
    }

    /// The first byte, time and file of each frame that comes out.
    fn heard(sound: &mut Sound, packets: Vec<Pes>) -> Result<Vec<(u8, i64, usize)>, String> {
        let mut out = Vec::new();
        for pes in packets {
            sound.push(pes, &mut out)?;
        }
        Ok(out
            .iter()
            .map(|frame| (frame.packet.payload[0], frame.packet.dts, frame.file))
            .collect())
    }

    #[test]
    fn frames_follow_on_exactly_when_the_times_are_rounded() {
        let mut sound = Sound::default();
        // 1024 samples are 1920 ticks; the second time is 1 ms late.
        let out = heard(
            &mut sound,
            vec![
                pes(&[frame(1, 50), frame(2, 60)].concat(), Some(9000), 0),
                pes(&frame(3, 50), Some(9000 + 3840 + 90), 500),
                pes(&frame(4, 50), None, 900),
                // 5 ms late is a step.
                pes(&frame(5, 50), Some(9000 + 4 * 1920 + 450), 1300),
            ],
        );
        assert_eq!(
            out.expect("read"),
            [
                (1, 4800, 0),
                (2, 5824, 0),
                (3, 6848, 500),
                (4, 7872, 900),
                (5, 4800 + 4096 + 240, 1300)
            ]
        );
        let params = sound.settings().expect("known").params();
        assert_eq!(params.extradata, [0x11, 0x90]);
        assert_eq!(params.timescale, Timescale(48_000));
    }

    #[test]
    fn the_length_of_a_packet_is_that_of_the_frames_that_start_in_it() {
        let known = Settings::of(&adts::header(&frame(0, 1)).expect("a header"));
        let sound = Sound::new(known.ok());
        let whole = [frame(1, 50), frame(2, 60), frame(3, 70)].concat();
        assert_eq!(sound.lasts(&whole), Some(3 * 1920));
        // From inside the first, and up to inside the last.
        assert_eq!(sound.lasts(&whole[20..]), Some(2 * 1920));
        assert_eq!(sound.lasts(&whole[20..140]), Some(2 * 1920));
        assert_eq!(sound.lasts(&whole[..127]), Some(3 * 1920));
        assert_eq!(sound.lasts(&[]), Some(0));
        // The settings are not known yet.
        assert_eq!(Sound::new(None).lasts(&whole), Some(3 * 1920));
        assert_eq!(Sound::new(None).lasts(&whole[20..]), Some(2 * 1920));
        assert_eq!(Sound::new(None).lasts(&[0xFF, 0, 0xFF]), None);
    }

    #[test]
    fn a_frame_may_start_in_one_packet_and_end_in_a_later_one() {
        let whole = [frame(1, 300), frame(2, 300), frame(3, 300)].concat();
        for cut in 1..whole.len() {
            let mut sound = Sound::default();
            let (a, b) = whole.split_at(cut);
            let (b, c) = b.split_at(b.len() / 2);
            let out = heard(
                &mut sound,
                vec![pes(a, Some(0), 0), pes(b, None, 1), pes(c, None, 2)],
            )
            .expect("read");
            let frames: Vec<(u8, i64)> = out.iter().map(|(fill, at, _)| (*fill, *at)).collect();
            assert_eq!(frames, [(1, 0), (2, 1024), (3, 2048)], "cut at {cut}");
        }
    }

    #[test]
    fn a_carried_frame_belongs_where_it_started_and_the_time_to_the_next() {
        let mut sound = Sound::default();
        let second = frame(2, 100);
        let out = heard(
            &mut sound,
            vec![
                pes(&[&frame(1, 50), &second[..40]].concat(), Some(0), 10),
                pes(&[&second[40..], &frame(3, 50)].concat(), Some(900_000), 20),
            ],
        );
        assert_eq!(
            out.expect("read"),
            [(1, 0, 10), (2, 1024, 10), (3, 480_000, 20)]
        );
    }

    #[test]
    fn a_frame_whose_end_is_missing_is_left_out_alone() {
        for short in [8, 20, 90] {
            let mut sound = Sound::default();
            let out = heard(
                &mut sound,
                vec![
                    pes(
                        &[&frame(1, 50), &frame(2, 100)[..short]].concat(),
                        Some(0),
                        0,
                    ),
                    pes(&frame(3, 30), Some(3 * 1920), 1),
                    pes(&frame(4, 30), Some(4 * 1920), 2),
                ],
            );
            let out = out.expect("read");
            assert_eq!(out, [(1, 0, 0), (3, 3072, 1), (4, 4096, 2)], "{short}");
        }
    }

    #[test]
    fn rubbish_between_frames_is_passed_over() {
        let known = Settings::of(&adts::header(&frame(0, 1)).expect("a header"));
        let mut sound = Sound::new(known.ok());
        let bytes = [
            vec![0xFF, 0xF1, 0x00, 0x12, 0xFF],
            frame(1, 50),
            frame(2, 50),
            vec![0xFF, 0xF1, 0x50, 0x80, 0x10, 0x00, 0x00, 0x00, 0x00],
            frame(3, 50),
        ]
        .concat();
        let out = heard(&mut sound, vec![pes(&bytes, Some(0), 0)]).expect("read");
        assert_eq!(out, [(1, 0, 0), (2, 1024, 0), (3, 2048, 0)]);
    }

    #[test]
    fn a_change_of_settings_is_refused_and_one_damaged_header_is_not() {
        let stream = |other: usize| {
            let before = (0..4).map(|_| frame(1, 50));
            let changed = (0..other).map(|_| with(4, 1, 2, 50));
            let after = (0..4).map(|_| frame(3, 50));
            let bytes: Vec<Vec<u8>> = before.chain(changed).chain(after).collect();
            heard(
                &mut Sound::default(),
                vec![pes(&bytes.concat(), Some(0), 0)],
            )
        };
        let out = stream(1).expect("read");
        assert_eq!(out.len(), 8);
        assert_eq!(
            out[4],
            (3, 5 * 1024, 0),
            "the time of the lost frame passes"
        );
        assert_eq!(
            stream(3).expect_err("refused"),
            "its audio changes part-way from AAC-LC, 48000 Hz, stereo to AAC-LC, 44100 Hz, mono, which one MP4 track can't hold"
        );
    }

    #[test]
    fn a_damaged_first_header_does_not_decide() {
        let mut sound = Sound::default();
        let bytes: Vec<Vec<u8>> = std::iter::once(with(4, 1, 9, 50))
            .chain((0..5).map(|_| frame(1, 50)))
            .collect();
        heard(&mut sound, vec![pes(&bytes.concat(), Some(0), 0)]).expect("read");
        assert!(sound.is_sure());
        assert_eq!(sound.settings().expect("known").rate, 48_000);
    }

    #[test]
    fn sound_an_mp4_cannot_describe_from_the_header_is_refused() {
        let error = heard(
            &mut Sound::default(),
            vec![pes(&with(3, 0, 1, 50), Some(0), 0)],
        )
        .expect_err("refused");
        assert!(error.contains("which channels it has"), "{error}");
    }

    #[test]
    fn a_checksum_in_the_header_is_not_part_of_the_sound() {
        let mut bytes = frame(7, 50);
        bytes[1] = 0xF0;
        let mut out = Vec::new();
        let mut sound = Sound::default();
        sound.push(pes(&bytes, Some(0), 0), &mut out).expect("read");
        assert_eq!(out[0].packet.payload, [7; 48]);
    }
}
