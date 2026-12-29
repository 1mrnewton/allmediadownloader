//! What a setting can't have.

use std::{collections::HashSet, error::Error, fmt, ops::RangeInclusive, path::Path};

use crate::{
    categories::{Category, read_name, read_sites, read_types},
    command::read_command,
    schedule::{Days, Slot},
    values::{
        CONNECTIONS, Change, DOWNLOADS_AT_ONCE, Field, LINES, MAX_CATEGORIES, MAX_TIMES, PORTS,
        Quality, RATIO, SEED_MINUTES, SPEED, UPLOAD_SLOTS,
    },
};

/// A value that a setting can't have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    /// The setting.
    pub field: Field,
    /// What it was to be set to, or the beginning of that. In a list it is
    /// the entry that is wrong. It can be as private as the setting is: a
    /// path, a command.
    pub value: String,
    /// What is wrong with it.
    pub why: String,
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { field, value, why } = self;
        write!(f, "`{}` can't be {value}: {why}", field.name())
    }
}

impl Error for Invalid {}

/// What is wrong, before it is said with which setting.
#[derive(Debug, PartialEq)]
pub(crate) struct Wrong {
    pub(crate) value: String,
    pub(crate) why: String,
}

impl Wrong {
    /// Of a longer value or reason, this many characters are kept.
    const SHOWN: usize = 80;

    pub(crate) fn new(value: &str, why: &str) -> Self {
        Self {
            value: shortened(value, Self::SHOWN),
            why: shortened(why, 2 * Self::SHOWN),
        }
    }

    pub(crate) fn of(self, field: Field) -> Invalid {
        let Self { value, why } = self;
        Invalid { field, value, why }
    }
}

/// The text, or its beginning if it has more characters than this.
pub(crate) fn shortened(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.to_owned(),
    }
}

type Checked = Result<(), Wrong>;

/// Whether the setting can have the value.
pub(crate) fn change(change: &Change) -> Checked {
    match change {
        Change::SaveTo(Some(path)) | Change::Ffmpeg(Some(path)) => {
            path_text(path)?;
            ensure(
                path.is_absolute(),
                &shown(path),
                "it has to be a whole path",
            )
        }
        Change::DownloadsAtOnce(number) => within(&DOWNLOADS_AT_ONCE, *number),
        Change::Connections(number) => within(&CONNECTIONS, *number),
        Change::ThenRun(command) => {
            ensure(
                !command.contains('\0'),
                &quoted(command),
                "it has a zero byte",
            )?;
            let words = read_command(command);
            words.map_or_else(|why| ensure(false, &quoted(command), &why), |_| Ok(()))
        }
        Change::LimitDownload(limit) | Change::LimitUpload(limit) => within(&SPEED, limit.kbs),
        Change::DefaultQuality(Quality::UpTo(lines)) => within(&LINES, *lines),
        Change::DefaultQuality(Quality::Selector(text)) => {
            ensure(!text.trim().is_empty(), &quoted(text), "it is empty")
        }
        Change::Subtitles(Some(tag)) => {
            let is_part = |part: &str| {
                (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
            };
            let is_tag = tag.split('-').all(is_part);
            ensure(is_tag, &quoted(tag), "it is no language tag, such as en")
        }
        Change::Times(slots) => {
            few(slots.len(), MAX_TIMES)?;
            slots.iter().try_for_each(slot)
        }
        Change::Categories(categories) => {
            few(categories.len(), MAX_CATEGORIES)?;
            let mut names = Names::default();
            categories.iter().try_for_each(|one| names.category(one))
        }
        Change::TorrentPort(Some(port)) => within(&PORTS, *port),
        Change::SeedRatio(limit) => {
            let tenths = |n: u32| format!("{}.{}", n / 10, n % 10);
            let (least, most) = (tenths(*RATIO.start()), tenths(*RATIO.end()));
            let why = format!("it goes from {least} to {most}");
            ensure(RATIO.contains(&limit.tenths), &tenths(limit.tenths), &why)
        }
        Change::SeedTime(limit) => within(&SEED_MINUTES, limit.minutes),
        Change::UploadSlots(number) => within(&UPLOAD_SLOTS, *number),
        // These have no value that would be wrong.
        Change::Theme(_)
        | Change::Density(_)
        | Change::ReduceMotion(_)
        | Change::OnClose(_)
        | Change::Notify(_)
        | Change::WatchClipboard(_)
        | Change::SaveTo(None)
        | Change::WhenDone(_)
        | Change::WhenAllDone(_)
        | Change::AskQuality(_)
        | Change::DefaultQuality(Quality::Best | Quality::Compatible | Quality::Audio)
        | Change::Subtitles(None)
        | Change::Ffmpeg(None)
        | Change::Scheduled(_)
        | Change::TorrentPort(None)
        | Change::FindPeers(_)
        | Change::CheckUpdates(_) => Ok(()),
    }
}

/// Whether a row of the schedule can be one.
pub(crate) fn slot(slot: &Slot) -> Checked {
    let shown = format!("{} to {}", slot.start, slot.stop);
    ensure(slot.days != Days::of([]), &shown, "it is on no day")?;
    slot.limit.map_or(Ok(()), |kbs| within(&SPEED, kbs))
}

/// The names of the categories before the next one.
#[derive(Default)]
pub(crate) struct Names(HashSet<String>);

impl Names {
    /// Whether a category can stand after those that were checked before it.
    ///
    /// What the user types goes through [`read_name`], [`read_types`] and
    /// [`read_sites`]. So whatever they leave as it is, is right.
    pub(crate) fn category(&mut self, category: &Category) -> Checked {
        let wrong = |why: &str| Wrong::new(&quoted(&category.name), why);
        let name = read_name(&category.name, std::iter::empty()).map_err(|why| wrong(&why))?;
        if name != category.name {
            return Err(wrong("its name has spaces that it doesn't need"));
        }
        type Read = fn(&str) -> Result<Vec<String>, String>;
        for (rules, read) in [
            (&category.types, read_types as Read),
            (&category.sites, read_sites),
        ] {
            for rule in rules {
                if read(rule).map_err(|why| wrong(&why))? != [rule.as_str()] {
                    return Err(wrong(&format!("{} is not written so", quoted(rule))));
                }
            }
        }
        if let Some(folder) = &category.folder {
            path_text(folder).map_err(|path| wrong(&path.why))?;
            let is_inside = folder
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
            if !folder.is_absolute() && !is_inside {
                return Err(wrong("its folder is no whole path"));
            }
        }
        if self.0.insert(name.to_lowercase()) {
            Ok(())
        } else {
            Err(wrong("there is one with this name before it"))
        }
    }
}

/// How many entries a list can have.
pub(crate) fn few(entries: usize, most: usize) -> Checked {
    let why = format!("there can be {most} at most");
    ensure(entries <= most, &format!("{entries} entries"), &why)
}

fn within<T: PartialOrd + fmt::Display>(numbers: &RangeInclusive<T>, number: T) -> Checked {
    let why = format!("it goes from {} to {}", numbers.start(), numbers.end());
    ensure(numbers.contains(&number), &number.to_string(), &why)
}

/// A path is saved as text.
fn path_text(path: &Path) -> Checked {
    let is_text = path.to_str().is_some_and(|text| !text.contains('\0'));
    ensure(
        is_text,
        &shown(path),
        "it has a character that can't be saved",
    )?;
    ensure(path != Path::new(""), &shown(path), "it is empty")
}

fn shown(path: &Path) -> String {
    quoted(&path.to_string_lossy())
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", shortened(text, 60))
}

fn ensure(is_right: bool, value: &str, why: &str) -> Checked {
    if is_right {
        Ok(())
    } else {
        Err(Wrong::new(value, why))
    }
}
