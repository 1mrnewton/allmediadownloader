//! Sound that is compared as sound.
//!
//! [`crate::compare`] holds files against each other by their samples. That
//! says nothing once sound was encoded again, where every encoder comes to
//! other bytes, and little about raw AAC, whose frames each program wraps in
//! its own way. So here ffmpeg takes the frames out of their wrapping, or
//! decodes a file, and the numbers it gives are compared. Where sound starts is
//! also asked of Apple's tools, which decide that in their own way.

use std::{fs, path::Path, process::Command};

/// How far the error of MP3 has to lie below the sound it was made of, in
/// decibels, with tones and a little noise.
pub const BELOW_TONES: f64 = 25.0;

/// The same with noise alone, the hardest there is for an encoder. LAME comes
/// to little more at the same setting.
pub const BELOW_NOISE: f64 = 5.0;

/// How much further the error may come up than that of ffmpeg's encoder.
pub const WORSE: f64 = 3.0;

/// The samples in a frame of MP3 above 24 000 samples a second.
pub const MP3_FRAME: usize = 1152;

/// The sound of a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Sound {
    pub rate: u32,
    pub channels: usize,
    /// The samples of all channels in turn. Full scale is 1.
    pub samples: Vec<f32>,
}

/// What ffmpeg says of every raw AAC file, its own among them: such a file has
/// no place for its length.
const NO_LENGTH: &str = "Estimating duration from bitrate, this may be inaccurate";

fn run(command: &mut Command) -> Result<Vec<u8>, String> {
    let done = command
        .output()
        .map_err(|error| format!("{command:?}: {error}"))?;
    let words = String::from_utf8_lossy(&done.stderr);
    let words: Vec<&str> = words
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.contains(NO_LENGTH))
        .collect();
    if !done.status.success() || !words.is_empty() {
        return Err(format!("{command:?}: {}", words.join("; ")));
    }
    Ok(done.stdout)
}

fn ffmpeg(program: &Path, file: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .args(["-hide_banner", "-nostdin", "-v", "warning", "-i"])
        .arg(file);
    command
}

/// Makes a file with this ffmpeg. `args` is split at spaces.
pub fn make(program: &Path, args: &str, to: &Path) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .args(["-hide_banner", "-nostdin", "-v", "error", "-y"])
        .args(args.split_whitespace())
        .arg(to);
    run(&mut command).map(drop)
}

/// Decodes the whole of a file. A warning is an error: a file that is in order
/// gives none.
pub fn decode(program: &Path, file: &Path) -> Result<Sound, String> {
    // The format with the shortest head that says the rate and the channels.
    let mut command = ffmpeg(program, file);
    command.args(["-map", "0:a:0", "-c:a", "pcm_f32be", "-f", "au", "-"]);
    au(&run(&mut command)?).ok_or_else(|| "ffmpeg gave no sound".into())
}

/// The sound of a file in the format of `decode`, in 32-bit floats.
fn au(bytes: &[u8]) -> Option<Sound> {
    let word = |at: usize| {
        let bytes = bytes.get(at..at + 4)?;
        Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    };
    let start = usize::try_from(word(4)?).ok()?;
    let (words, _) = bytes.get(start..)?.as_chunks::<4>();
    let samples = words.iter().map(|word| f32::from_be_bytes(*word));
    Some(Sound {
        rate: word(16)?,
        channels: usize::try_from(word(20)?).ok()?,
        samples: samples.collect(),
    })
}

/// Apple's converters, which come with every Mac.
const AFCONVERT: &str = "/usr/bin/afconvert";
const AVCONVERT: &str = "/usr/bin/avconvert";

/// Whether they are there.
pub fn has_apples() -> bool {
    [AFCONVERT, AVCONVERT]
        .iter()
        .all(|tool| Path::new(tool).exists())
}

/// Decodes the sound of a file with Apple's decoder, by what the track itself
/// says is played. `spare` is a place for a file in between.
pub fn decode_by_apple(file: &Path, spare: &Path) -> Result<Sound, String> {
    let mut command = Command::new(AFCONVERT);
    command
        .args(["-f", "NeXT", "-d", "BEF32"])
        .args([file, spare]);
    run(&mut command)?;
    let bytes = fs::read(spare).map_err(|error| error.to_string())?;
    fs::remove_file(spare).map_err(|error| error.to_string())?;
    au(&bytes).ok_or_else(|| "afconvert gave no sound".into())
}

/// The sound of a file as Apple's players have it, with the wait before it. It
/// is encoded again on the way, and as long as the file.
pub fn play_by_apple(file: &Path, spare: &Path) -> Result<Sound, String> {
    let played = spare.with_extension("m4a");
    let mut command = Command::new(AVCONVERT);
    command.args(["--preset", "PresetAppleM4A", "--source"]);
    command.arg(file).arg("--output").arg(&played);
    let done = command.output().map_err(|error| error.to_string())?;
    if !done.status.success() {
        let words = String::from_utf8_lossy(&done.stderr);
        return Err(format!("{command:?}: {}", words.trim()));
    }
    let sound = decode_by_apple(&played, spare);
    fs::remove_file(played).map_err(|error| error.to_string())?;
    sound
}

/// When the brightest picture of a file is shown, in seconds.
pub fn flash(program: &Path, file: &Path) -> Result<f64, String> {
    let mut command = ffmpeg(program, file);
    let print = "signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-";
    command.args(["-map", "0:v:0", "-vf", print, "-f", "null", "-"]);
    let bytes = run(&mut command)?;
    let lines = String::from_utf8_lossy(&bytes);
    // A line with the time of a picture, and one with how bright it is.
    let after = |line: &str, name: &str| {
        let (_, value) = line.split_once(name)?;
        value.trim().parse::<f64>().ok()
    };
    let (mut shown, mut brightest) = (None, (0.0, None));
    for line in lines.lines() {
        if let Some(time) = after(line, "pts_time:") {
            shown = Some(time);
        } else if let Some(bright) = after(line, "YAVG=")
            && bright > brightest.0
        {
            brightest = (bright, shown);
        }
    }
    brightest.1.ok_or_else(|| "ffmpeg gave no picture".into())
}

/// The size and the MD5 of every frame of AAC in a file, without the headers
/// that raw AAC and MPEG-TS put in front of them.
pub fn frames(program: &Path, file: &Path) -> Result<Vec<String>, String> {
    let mut command = ffmpeg(program, file);
    command.args(["-map", "0:a:0", "-c", "copy"]);
    command.args(["-bsf:a", "aac_adtstoasc", "-f", "framemd5", "-"]);
    let bytes = run(&mut command)?;
    let lines = String::from_utf8_lossy(&bytes);
    // The stream, two times and the length in units of the file, and then
    // what is wanted.
    let frames = lines.lines().filter(|line| !line.starts_with('#'));
    Ok(frames
        .map(|line| {
            // Behind it are words of ffmpeg's own on what was in a header.
            let words = line.split(',').skip(4).take(2).map(str::trim);
            words.collect::<Vec<_>>().join(" ")
        })
        .collect())
}

impl Sound {
    /// How many samples each channel has.
    pub fn len(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The place of the loudest sample.
    pub fn loudest(&self) -> usize {
        let samples = self.samples.iter().enumerate();
        let loudest = samples.max_by(|one, other| one.1.abs().total_cmp(&other.1.abs()));
        loudest.map_or(0, |(at, _)| at / self.channels.max(1))
    }

    /// How far the difference to `copy` lies below this sound, in decibels,
    /// as long as both last. Nothing is moved to make them fit.
    pub fn error_below(&self, copy: &Self) -> f64 {
        let square = |sum: f64, value: f64| sum + value * value;
        let both = || self.samples.iter().zip(&copy.samples);
        let sound = both().map(|(one, _)| f64::from(*one)).fold(0.0, square);
        let error = both()
            .map(|(one, other)| f64::from(one - other))
            .fold(0.0, square);
        10.0 * (sound / error.max(1e-12)).log10()
    }

    /// By how many samples `copy` comes later than this, looked for up to
    /// `reach` either way. Negative when it is earlier.
    pub fn late(&self, copy: &Self, reach: i64) -> i64 {
        // A stretch in the middle is enough, and one channel.
        const STRETCH: usize = 1024;
        let from = self.len().saturating_sub(STRETCH) / 2;
        let at = |sound: &Self, at: usize, by: i64| {
            let at = at.checked_add_signed(isize::try_from(by).ok()?)?;
            sound.samples.get(at * sound.channels).copied()
        };
        let apart = |by: i64| {
            let stretch = from..from + STRETCH;
            stretch
                .map(|n| {
                    let one = at(self, n, 0).unwrap_or(0.0);
                    f64::from(one - at(copy, n, by).unwrap_or(0.0)).powi(2)
                })
                .sum::<f64>()
        };
        (-reach..=reach)
            .map(|by| (apart(by), by))
            .min_by(|one, other| one.0.total_cmp(&other.0))
            .map_or(0, |(_, by)| by)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize, channels: usize) -> Sound {
        let mut state = 7u32;
        let samples = std::iter::repeat_with(|| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (f64::from(state) / f64::from(u32::MAX) - 0.5) as f32
        });
        Sound {
            rate: 44_100,
            channels,
            samples: samples.take(len * channels).collect(),
        }
    }

    #[test]
    fn a_copy_that_is_moved_is_found_out_and_by_how_much() {
        let sound = noise(20_000, 2);
        assert_eq!(sound.late(&sound, 100), 0);
        assert!(sound.error_below(&sound) > 100.0);
        let mut later = sound.clone();
        later.samples.splice(0..0, [0.0; 2 * 23]);
        assert_eq!(sound.late(&later, 100), 23);
        assert_eq!(later.late(&sound, 100), -23);
        assert!(sound.error_below(&later) < 0.0);
    }

    #[test]
    fn a_click_is_found_in_any_channel() {
        let mut sound = noise(1000, 2);
        sound.samples[2 * 700 + 1] = -0.9;
        assert_eq!(sound.loudest(), 700);
    }

    #[test]
    fn an_error_is_measured_against_the_sound() {
        let sound = noise(1000, 1);
        let mut quieter = sound.clone();
        quieter
            .samples
            .iter_mut()
            .for_each(|sample| *sample *= 0.99);
        assert!((sound.error_below(&quieter) - 40.0).abs() < 0.01);
    }
}
