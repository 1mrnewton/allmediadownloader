//! The settings as JSON: one object with a field for each setting.
//!
//! What reads it is kind to what it finds, because nobody can repair the file
//! and the app has to start: a field that is wrong costs that setting and no
//! other. What a newer version of the app wrote is kept.

use std::{collections::BTreeMap, error::Error, fmt};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{
    check::{self, Invalid, Wrong, shortened},
    settings::Settings,
    values::{Change, Field, MAX_CATEGORIES, MAX_TIMES, Values},
};

/// The form of the saved settings.
///
/// A new setting needs no new version: older ones keep it, and newer ones
/// read a file without it. A version is for settings that move, so that
/// `from_json` can bring them along. A setting whose values change their form
/// gets a new name, so that older versions don't take them for wrong ones.
pub(crate) const VERSION: u32 = 1;

const VERSION_FIELD: &str = "version";

/// Something in saved settings that could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// None of it could, for this reason. All settings have their defaults.
    Unreadable(String),
    /// The version is no number, but this. The rest was read as if it had the
    /// one of today.
    Version(String),
    /// A setting has a value it can't have, so it has its default. In the
    /// schedule and the categories only the entry that is wrong is left out,
    /// unless nothing remains.
    Invalid(Invalid),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(why) => write!(f, "the settings can't be read: {why}"),
            Self::Version(value) => write!(f, "`{VERSION_FIELD}` can't be {value}"),
            Self::Invalid(invalid) => invalid.fmt(f),
        }
    }
}

impl Error for Problem {}

impl Settings {
    /// The settings as JSON, at most [`Settings::MAX_BYTES`] long.
    pub fn to_json(&self) -> String {
        #[derive(Serialize)]
        struct Known<'a> {
            version: u32,
            #[serde(flatten)]
            values: &'a Values,
        }
        let known = Known {
            version: self.version,
            values: &self.values,
        };
        // Only a path that is no text could not be written, and there is none.
        let mut json = serde_json::to_string(&known).expect("every value has a form in JSON");
        json.pop(); // The closing brace.
        for (name, value) in &self.unknown {
            json.push(',');
            json.push_str(&serde_json::Value::from(name.as_str()).to_string());
            json.push(':');
            json.push_str(value);
        }
        json.push('}');
        json
    }

    /// Reads settings from their JSON. There always are some, whatever it is,
    /// and a list of what could not be read.
    ///
    /// - A field that is missing has its default. That is no problem.
    /// - A field that is wrong has its default too, and is a
    ///   [`Problem::Invalid`]. The next [`Settings::to_json`] no longer has
    ///   the wrong value.
    /// - A field with an unknown name is kept as it is and written again.
    ///   That goes for the fields of the settings, not for more facts within
    ///   a category, a row of the schedule or a speed limit
    ///   (`limit_download`, `limit_upload`).
    /// - What is no JSON object, or longer than [`Settings::MAX_BYTES`], is
    ///   [`Problem::Unreadable`].
    pub fn from_json(json: impl AsRef<[u8]>) -> (Self, Vec<Problem>) {
        let mut problems = Vec::new();
        let settings = read(json.as_ref(), &mut problems).unwrap_or_else(|why| {
            problems = vec![Problem::Unreadable(shortened(&why, 200))];
            Self::default()
        });
        (settings, problems)
    }
}

/// The settings with their problems, or why there are none.
fn read(json: &[u8], problems: &mut Vec<Problem>) -> Result<Settings, String> {
    let too_long = || format!("they have more than {} bytes", Settings::MAX_BYTES);
    if json.len() > Settings::MAX_BYTES {
        return Err(too_long());
    }
    let json = str::from_utf8(json).map_err(|error| error.to_string())?;
    let mut fields: BTreeMap<String, &RawValue> =
        serde_json::from_str(json).map_err(|error| error.to_string())?;

    let mut settings = Settings::default();
    if let Some(version) = fields.remove(VERSION_FIELD) {
        match serde_json::from_str::<u32>(version.get()) {
            // A newer one stays: what that version made of the settings is
            // all there, among the fields that are unknown here.
            Ok(version) => settings.version = version.max(VERSION),
            Err(_) => problems.push(Problem::Version(shortened(version.get(), 80))),
        }
    }
    for field in Field::ALL {
        let Some(json) = fields.remove(field.name()) else {
            continue;
        };
        let mut wrong = Vec::new();
        let change = read_field(*field, json.get(), &mut wrong);
        problems.extend(wrong.into_iter().map(|w| Problem::Invalid(w.of(*field))));
        if let Some(change) = change {
            settings.values.replace(change);
        }
    }
    let unknown = fields.into_iter();
    settings.unknown = unknown
        .map(|(name, value)| (name, value.get().to_owned()))
        .collect();

    // It was short enough, but may be written in more words than it came in.
    if settings.to_json().len() > Settings::MAX_BYTES {
        return Err(too_long());
    }
    Ok(settings)
}

/// The value of a field, if there is any that can be used.
fn read_field(field: Field, json: &str, wrong: &mut Vec<Wrong>) -> Option<Change> {
    match field {
        Field::Times => list(json, MAX_TIMES, check::slot, wrong).map(Change::Times),
        Field::Categories => {
            let mut names = check::Names::default();
            let check = |one: &_| names.category(one);
            list(json, MAX_CATEGORIES, check, wrong).map(Change::Categories)
        }
        field => {
            let read = field.read(json).map_err(|error| not_read(json, &error));
            let checked = read.and_then(|change| check::change(&change).map(|()| change));
            checked.map_err(|one| wrong.push(one)).ok()
        }
    }
}

/// The entries of a list without those that are wrong. `None` if it is no
/// list, or if none of its entries is right.
fn list<'a, T: Deserialize<'a>>(
    json: &'a str,
    most: usize,
    mut check: impl FnMut(&T) -> Result<(), Wrong>,
    wrong: &mut Vec<Wrong>,
) -> Option<Vec<T>> {
    let entries: Result<Vec<&RawValue>, _> = serde_json::from_str(json);
    let entries = entries.map_err(|error| not_read(json, &error));
    let entries = entries.and_then(|list| check::few(list.len(), most).map(|()| list));
    let entries = entries.map_err(|one| wrong.push(one)).ok()?;
    let is_empty = entries.is_empty();
    let read = |entry: &'a RawValue| {
        let json = entry.get();
        let read = serde_json::from_str(json).map_err(|error| not_read(json, &error));
        let checked = read.and_then(|entry| check(&entry).map(|()| entry));
        checked.map_err(|one| wrong.push(one)).ok()
    };
    let right: Vec<T> = entries.into_iter().filter_map(read).collect();
    (is_empty || !right.is_empty()).then_some(right)
}

fn not_read(json: &str, error: &serde_json::Error) -> Wrong {
    Wrong::new(json, &error.to_string())
}
