//! When each track of the output starts and how long it plays.
//!
//! An MP4 track has two clocks. Its samples carry decode and presentation
//! times in the track's own timescale, and its edit list says which part of
//! that is shown and when: an empty edit holds the track back, and a media
//! edit names the presentation time that plays first and for how long.
//! Players add the two up, so a copy has to carry both.
//!
//! The output's samples always start at decode time zero, because that is
//! what a plain MP4 file can hold. A fragmented input may start anywhere: a
//! piece cut from the middle of a stream starts at the time it had there.
//! The difference goes into the edit list, so that every sample is shown at
//! the moment the input showed it, with one change: when even the earliest
//! track starts late, all tracks are moved up together until it starts at
//! zero. Tracks keep their distance from each other; the file loses only
//! the empty stretch in front.
//!
//! Everything here is arithmetic on plain numbers, with no file and no
//! Cutlass type, so it is tested on its own.

/// One entry of an edit list, as the file holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cut {
    /// How long the entry lasts, in the movie's timescale.
    pub(crate) duration: u64,
    /// The presentation time that plays first, in the track's timescale, or
    /// `None` for an empty edit: nothing of the track is shown.
    pub(crate) media_time: Option<i64>,
    /// The speed as 16.16 fixed point; [`NORMAL_RATE`] is as recorded.
    pub(crate) rate: u32,
}

/// A media rate of one: the track plays at the speed it was recorded.
pub(crate) const NORMAL_RATE: u32 = 0x0001_0000;

/// What the copy saw of one track's samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    /// The decode time the input gave the first sample. The output gives
    /// that sample decode time zero, and the times below count from there.
    pub(crate) first_decode: i64,
    /// The earliest presentation time of any sample.
    pub(crate) first_shown: i64,
    /// The latest end of any sample: its presentation time plus its length.
    pub(crate) last_shown_end: i64,
}

/// One track as it goes into the output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Track {
    /// Ticks per second of the track's sample times.
    pub(crate) timescale: u32,
    /// Ticks per second of the durations in its edits: the input movie's, or
    /// for a note its own.
    pub(crate) movie_timescale: u32,
    /// The edit list the input had; empty when it had none.
    pub(crate) edits: Vec<Cut>,
    /// Whether the output says what is played even when that is all of it, from
    /// its start. Not every player takes saying nothing for that.
    pub(crate) is_spelled_out: bool,
    /// `None` for a track without samples.
    pub(crate) span: Option<Span>,
}

/// An edit list that cannot be carried into the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NotCarried;

/// The largest movie timescale picked from the track timescales. Above it
/// the durations in the movie header overflow 32 bits within the hour.
const MAX_MOVIE_TIMESCALE: u64 = 1_000_000;

/// The movie timescale for tracks with these timescales, video flagged.
///
/// It is the smallest timescale every track's times fit exactly, their
/// least common multiple, so that an edit can start and end on a sample
/// boundary of any track. When that grows too large, the first video
/// track's timescale is used, and a thousand when there is no usable one.
pub(crate) fn movie_timescale(tracks: &[(u32, bool)]) -> u32 {
    let mut common = 0u64;
    for scale in tracks.iter().map(|(scale, _)| u64::from(*scale)) {
        if scale == 0 || common > MAX_MOVIE_TIMESCALE {
            continue;
        }
        common = match common {
            0 => scale,
            _ => common / gcd(common, scale) * scale,
        };
    }
    if (1..=MAX_MOVIE_TIMESCALE).contains(&common) {
        return u32::try_from(common).unwrap_or(1000);
    }
    tracks
        .iter()
        .find(|(scale, video)| *video && (1..=MAX_MOVIE_TIMESCALE).contains(&u64::from(*scale)))
        .map_or(1000, |(scale, _)| *scale)
}

fn gcd(mut left: u64, mut right: u64) -> u64 {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left
}

/// How an input's edit list starts its track, when the list is of the usual
/// shape: nothing, or empty edits followed by one media edit at normal
/// speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Lead {
    /// The empty edits in front, in the input movie's timescale.
    dwell: u64,
    /// The presentation time the media edit starts at.
    start: i64,
    /// The media edit's own length in the input movie's timescale; zero
    /// when the file leaves it open, as fragmented files do.
    length: u64,
}

impl Lead {
    /// `None` for a list of another shape: several media edits, a changed
    /// speed, or an empty edit after the media.
    fn of(edits: &[Cut]) -> Option<Self> {
        let mut lead = Self {
            dwell: 0,
            start: 0,
            length: 0,
        };
        let mut media_seen = false;
        for cut in edits {
            match cut.media_time {
                None if !media_seen => lead.dwell = lead.dwell.saturating_add(cut.duration),
                Some(start) if !media_seen && cut.rate == NORMAL_RATE => {
                    lead.start = start;
                    lead.length = cut.duration;
                    media_seen = true;
                }
                _ => return None,
            }
        }
        Some(lead)
    }

    /// The same for a list of another shape, read as far as it goes: the
    /// empty edits in front and the first media edit. Used only to tell
    /// which track starts first.
    fn roughly(edits: &[Cut]) -> Self {
        let dwell = edits
            .iter()
            .take_while(|cut| cut.media_time.is_none())
            .fold(0u64, |sum, cut| sum.saturating_add(cut.duration));
        let first = edits.iter().find(|cut| cut.media_time.is_some());
        Self {
            dwell,
            start: first.and_then(|cut| cut.media_time).unwrap_or(0),
            length: first.map_or(0, |cut| cut.duration),
        }
    }
}

/// `value * to / from`, rounded to the nearest whole number. Zero when
/// `from` is zero; saturating at the ends of `i64`.
fn rescale(value: i128, from: u32, to: u32) -> i64 {
    if from == 0 {
        return 0;
    }
    let from = i128::from(from);
    let scaled = value.saturating_mul(i128::from(to));
    let rounded = if scaled >= 0 {
        scaled.saturating_add(from / 2) / from
    } else {
        scaled.saturating_sub(from / 2) / from
    };
    i64::try_from(rounded).unwrap_or(if rounded < 0 { i64::MIN } else { i64::MAX })
}

/// `value * to / from`, rounded up, for a length that must not end before
/// its last sample does. Zero for a negative value.
fn rescale_up(value: i128, from: u32, to: u32) -> u64 {
    if from == 0 || value <= 0 {
        return 0;
    }
    let from = i128::from(from);
    let scaled = value.saturating_mul(i128::from(to));
    u64::try_from(scaled.saturating_add(from - 1) / from).unwrap_or(u64::MAX)
}

/// The moment a track's first sample is shown in its input, in seconds.
/// Negative when the edit list cuts into the start, as it does for the
/// priming samples of an AAC track.
fn shown_at(track: &Track, span: &Span, lead: &Lead) -> f64 {
    let dwell = lead.dwell as f64 / f64::from(track.movie_timescale.max(1));
    let first = span.first_decode as f64 + span.first_shown as f64 - lead.start as f64;
    dwell + first / f64::from(track.timescale.max(1))
}

/// The edit list of every output track, in the output movie's timescale.
///
/// A track with nothing to say gets an empty list, unless it is to be
/// [spelled out](Track::is_spelled_out), and the file is written without one for
/// it: it plays from its first sample to its last.
pub(crate) fn plan(tracks: &[Track], movie_timescale: u32) -> Result<Vec<Vec<Cut>>, NotCarried> {
    // The track that is shown first, when it is shown late: every track is
    // moved up by its start.
    let leads: Vec<Lead> = tracks
        .iter()
        .map(|track| Lead::of(&track.edits).unwrap_or_else(|| Lead::roughly(&track.edits)))
        .collect();
    let earliest = tracks
        .iter()
        .zip(&leads)
        .filter_map(|(track, lead)| {
            let span = track.span.as_ref()?;
            Some((shown_at(track, span, lead), track, span, lead))
        })
        .min_by(|left, right| left.0.total_cmp(&right.0))
        .filter(|(seconds, ..)| *seconds > 0.0);

    let mut planned = Vec::with_capacity(tracks.len());
    for track in tracks {
        let Some(span) = track.span else {
            planned.push(Vec::new());
            continue;
        };
        let Some(lead) = Lead::of(&track.edits) else {
            // A list of another shape is carried as it is, which is right
            // only while the track's own times are unchanged.
            if span.first_decode != 0 || earliest.is_some() {
                return Err(NotCarried);
            }
            planned.push(
                track
                    .edits
                    .iter()
                    .map(|cut| Cut {
                        duration: rescale_up(
                            i128::from(cut.duration),
                            track.movie_timescale,
                            movie_timescale,
                        ),
                        ..*cut
                    })
                    .collect(),
            );
            continue;
        };

        // How far everything moves up, in this track's ticks.
        let moved_up = earliest.map_or(0, |(_, first, first_span, first_lead)| {
            let media = i128::from(first_span.first_decode) + i128::from(first_span.first_shown)
                - i128::from(first_lead.start);
            rescale(media, first.timescale, track.timescale).saturating_add(rescale(
                i128::from(first_lead.dwell),
                first.movie_timescale,
                track.timescale,
            ))
        });
        // The moment output time zero of this track is shown, in its ticks.
        let zero_shown = i128::from(span.first_decode) - i128::from(lead.start)
            + i128::from(rescale(
                i128::from(lead.dwell),
                track.movie_timescale,
                track.timescale,
            ))
            - i128::from(moved_up);
        let first_shown = zero_shown + i128::from(span.first_shown);

        // Shown at or after the start: wait, then play from the first
        // sample. Shown before it: play from the sample that falls on zero.
        let (wait, start) = if first_shown >= 0 {
            (
                rescale_up(first_shown, track.timescale, movie_timescale),
                span.first_shown,
            )
        } else {
            let start = i64::try_from(-zero_shown).unwrap_or(i64::MAX);
            (0, start.min(span.last_shown_end))
        };
        let rest = rescale_up(
            i128::from(span.last_shown_end) - i128::from(start),
            track.timescale,
            movie_timescale,
        );
        // A length the input states is kept when it ends the track early:
        // that is how a file trims the padding after its last sound.
        let stated = rescale_up(
            i128::from(lead.length),
            track.movie_timescale,
            movie_timescale,
        );
        let length = if stated > 0 && stated < rest {
            stated
        } else {
            rest
        };

        let mut cuts = Vec::with_capacity(2);
        if wait == 0 && start == 0 && length == rest && !track.is_spelled_out {
            planned.push(cuts);
            continue;
        }
        if wait > 0 {
            cuts.push(Cut {
                duration: wait,
                media_time: None,
                rate: NORMAL_RATE,
            });
        }
        cuts.push(Cut {
            duration: length,
            media_time: Some(start),
            rate: NORMAL_RATE,
        });
        planned.push(cuts);
    }
    Ok(planned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(duration: u64, start: i64) -> Cut {
        Cut {
            duration,
            media_time: Some(start),
            rate: NORMAL_RATE,
        }
    }

    fn empty(duration: u64) -> Cut {
        Cut {
            duration,
            media_time: None,
            rate: NORMAL_RATE,
        }
    }

    /// 25 frames a second in 12800 ticks, first shown two frames in, as an
    /// encoder with B-frames writes it.
    fn video(first_decode: i64, edits: Vec<Cut>) -> Track {
        Track {
            timescale: 12_800,
            movie_timescale: 1000,
            edits,
            is_spelled_out: false,
            span: Some(Span {
                first_decode,
                first_shown: 1024,
                last_shown_end: 12_800 + 1024,
            }),
        }
    }

    /// 45 AAC frames at 44.1 kHz, the last one cut to 68 samples.
    fn audio(first_decode: i64, edits: Vec<Cut>) -> Track {
        Track {
            timescale: 44_100,
            movie_timescale: 1000,
            edits,
            is_spelled_out: false,
            span: Some(Span {
                first_decode,
                first_shown: 0,
                last_shown_end: 45_124,
            }),
        }
    }

    #[test]
    fn movie_timescales() {
        assert_eq!(movie_timescale(&[(90_000, true), (48_000, false)]), 720_000);
        assert_eq!(movie_timescale(&[(12_800, true)]), 12_800);
        assert_eq!(movie_timescale(&[(44_100, false)]), 44_100);
        // 12800 and 44100 only meet at 5644800: the video's own is used.
        assert_eq!(movie_timescale(&[(12_800, true), (44_100, false)]), 12_800);
        assert_eq!(movie_timescale(&[(44_100, false), (12_800, true)]), 12_800);
        // Two sound tracks that do not meet, and no video.
        assert_eq!(movie_timescale(&[(44_100, false), (999_983, false)]), 1000);
        assert_eq!(movie_timescale(&[]), 1000);
        assert_eq!(movie_timescale(&[(0, true)]), 1000);
    }

    #[test]
    fn a_plain_file_keeps_its_edits() {
        // What ffmpeg writes for B-frames and for AAC priming.
        let tracks = [
            video(0, vec![media(1000, 1024)]),
            audio(0, vec![media(1000, 1024)]),
        ];
        let planned = plan(&tracks, 12_800).expect("planned");
        assert_eq!(planned[0], [media(12_800, 1024)]);
        // One second of 12800 ticks, starting after the priming frame.
        assert_eq!(planned[1], [media(12_800, 1024)]);
    }

    #[test]
    fn a_track_with_nothing_to_say_gets_no_edit_list() {
        let plain = Track {
            timescale: 12_800,
            movie_timescale: 1000,
            edits: vec![],
            is_spelled_out: false,
            span: Some(Span {
                first_decode: 0,
                first_shown: 0,
                last_shown_end: 12_800,
            }),
        };
        assert_eq!(plan(std::slice::from_ref(&plain), 12_800), Ok(vec![vec![]]));
        // An edit that says "all of it, from the start" says nothing too.
        let stated = Track {
            edits: vec![media(1000, 0)],
            ..plain
        };
        assert_eq!(plan(&[stated], 12_800), Ok(vec![vec![]]));
        let no_samples = Track {
            timescale: 12_800,
            movie_timescale: 1000,
            edits: vec![media(1000, 1024)],
            is_spelled_out: false,
            span: None,
        };
        assert_eq!(plan(&[no_samples], 12_800), Ok(vec![vec![]]));
    }

    #[test]
    fn what_is_spelled_out_has_an_edit_for_all_of_it() {
        let spelled = |track: Track| Track {
            is_spelled_out: true,
            ..track
        };
        // Beside a picture, and with an edit in the input that leaves out nothing.
        let tracks = [video(0, vec![]), spelled(audio(0, vec![]))];
        let planned = plan(&tracks, 44_100).expect("planned");
        assert_eq!(planned[1], [media(45_124, 0)]);
        let planned = plan(&[spelled(audio(0, vec![media(0, 0)]))], 44_100);
        assert_eq!(planned, Ok(vec![vec![media(45_124, 0)]]));
        // One that leaves out something stays what it is.
        let edited = spelled(audio(0, vec![media(900, 1024)]));
        assert_eq!(plan(&[edited], 44_100), Ok(vec![vec![media(39_690, 1024)]]));
        let empty = Track {
            span: None,
            ..spelled(audio(0, vec![]))
        };
        assert_eq!(plan(&[empty], 44_100), Ok(vec![vec![]]));
    }

    #[test]
    fn a_fragmented_file_without_edits_starts_at_its_first_picture() {
        // Video alone: the first picture is two frames in, and nothing
        // else starts earlier, so the file is moved up to start with it.
        let alone = plan(&[video(0, vec![])], 12_800).expect("planned");
        assert_eq!(alone, [[media(12_800, 1024)]]);

        // With sound from time zero the picture keeps its two frames.
        let both = plan(&[video(0, vec![]), audio(0, vec![])], 12_800).expect("planned");
        assert_eq!(both[0], [empty(1024), media(12_800, 1024)]);
        assert_eq!(both[1], []);
    }

    #[test]
    fn an_open_length_becomes_the_rest_of_the_track() {
        // A fragmented file's edit has no length: 0 means "to the end".
        let planned = plan(&[video(0, vec![media(0, 1024)])], 12_800).expect("planned");
        assert_eq!(planned, [[media(12_800, 1024)]]);
    }

    #[test]
    fn a_stated_length_that_trims_the_end_is_kept() {
        // 44 whole frames and a bit are in the file; the edit plays 0.9 s.
        let planned = plan(&[audio(0, vec![media(900, 1024)])], 44_100).expect("planned");
        assert_eq!(planned, [[media(39_690, 1024)]]);
        // A length past the end is cut to the end.
        let planned = plan(&[audio(0, vec![media(5000, 1024)])], 44_100).expect("planned");
        assert_eq!(planned, [[media(44_100, 1024)]]);
    }

    #[test]
    fn a_late_start_is_moved_up_and_the_distance_between_tracks_kept() {
        // Pieces of a stream as an HLS packager writes them: both tracks
        // held back, the picture 24 ms more than the sound.
        let tracks = [
            video(0, vec![empty(80), media(0, 1024)]),
            audio(0, vec![empty(56), media(0, 0)]),
        ];
        let planned = plan(&tracks, 12_800).expect("planned");
        // 24 ms, which is 307 ticks of 12800.
        assert_eq!(planned[0], [empty(307), media(12_800, 1024)]);
        assert_eq!(planned[1], []);
    }

    #[test]
    fn a_piece_from_the_middle_of_a_stream_starts_at_zero() {
        // Both tracks start an hour in, the sound 10 ms after the picture.
        let hour_video = 3600 * 12_800;
        let hour_audio = 3600 * 44_100 + 441;
        let tracks = [
            video(hour_video, vec![media(0, 1024)]),
            audio(hour_audio, vec![]),
        ];
        let planned = plan(&tracks, 12_800).expect("planned");
        assert_eq!(planned[0], [media(12_800, 1024)]);
        // 10 ms is 128 ticks of 12800.
        assert_eq!(planned[1], [empty(128), media(13_098, 0)]);
    }

    #[test]
    fn a_start_inside_the_first_sample_is_kept() {
        // Sound whose first sample starts 5 ms before zero: it is cut
        // into, so that it plays from the sample that falls on zero.
        let tracks = [
            video(0, vec![media(1000, 1024)]),
            Track {
                span: Some(Span {
                    first_decode: -220,
                    first_shown: 0,
                    last_shown_end: 44_100,
                }),
                ..audio(0, vec![])
            },
        ];
        let planned = plan(&tracks, 12_800).expect("planned");
        assert_eq!(planned[0], [media(12_800, 1024)]);
        assert_eq!(planned[1], [media(12_737, 220)]);
    }

    #[test]
    fn an_unusual_list_is_carried_only_where_times_did_not_move() {
        let twice = vec![media(500, 1024), media(500, 6400)];
        let planned = plan(&[video(0, twice.clone())], 12_800).expect("planned");
        assert_eq!(planned, [[media(6400, 1024), media(6400, 6400)]]);

        let slow = vec![Cut {
            rate: NORMAL_RATE / 2,
            ..media(2000, 1024)
        }];
        let planned = plan(&[video(0, slow.clone())], 1000).expect("planned");
        assert_eq!(planned, [slow]);

        // From the middle of a stream the list no longer means the same.
        assert_eq!(plan(&[video(9000, twice.clone())], 12_800), Err(NotCarried));
        // Nor next to a track that moves everything up.
        let late = Track {
            edits: vec![empty(500), media(0, 0)],
            ..audio(0, vec![])
        };
        let held = vec![empty(900), media(500, 1024), media(500, 6400)];
        assert_eq!(plan(&[video(0, held), late], 12_800), Err(NotCarried));
    }

    #[test]
    fn rescaling_rounds_and_does_not_overflow() {
        assert_eq!(rescale(1, 3, 1), 0);
        assert_eq!(rescale(2, 3, 1), 1);
        assert_eq!(rescale(-2, 3, 1), -1);
        assert_eq!(rescale(5, 0, 7), 0);
        assert_eq!(rescale(i128::MAX, 1, 2), i64::MAX);
        assert_eq!(rescale(i128::MIN, 1, 2), i64::MIN);
        assert_eq!(rescale_up(1, 3, 1), 1);
        assert_eq!(rescale_up(3, 3, 1), 1);
        assert_eq!(rescale_up(-3, 3, 1), 0);
        assert_eq!(rescale_up(i128::MAX, 1, 2), u64::MAX);
    }
}
