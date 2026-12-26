use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error as _},
};

use crate::Version;

/// The versions of the app a file is for: the field `app` of a payload, as in
/// `{"from": "0.2.0", "before": "0.4.0"}`. The default is every version, for a
/// file without that field.
///
/// Reading is strict, because a condition that is lost makes a file count
/// where it must not: `null`, for the whole or for one of the two, is refused,
/// and so are a field with another name and a range with nothing in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppRange {
    from: Option<Version>,
    /// The first version that is too new.
    before: Option<Version>,
}

impl AppRange {
    pub fn contains(&self, app: Version) -> bool {
        self.from.is_none_or(|from| from <= app) && self.before.is_none_or(|before| app < before)
    }
}

impl<'de> Deserialize<'de> for AppRange {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(
            deny_unknown_fields,
            expecting = "an object with the first version, the first that is too new, or both"
        )]
        struct Raw {
            #[serde(default, deserialize_with = "present")]
            from: Option<String>,
            #[serde(default, deserialize_with = "present")]
            before: Option<String>,
        }
        let version = |text: Option<String>| match text {
            None => Ok(None),
            // The three numbers and nothing else, which `parse` alone allows.
            Some(text) => match text.parse::<Version>() {
                Ok(version) if version.to_string() == text => Ok(Some(version)),
                _ => Err(D::Error::custom(format_args!(
                    "{text:?} is not a version (1.2.3)"
                ))),
            },
        };
        let raw = Raw::deserialize(deserializer)?;
        let range = Self {
            from: version(raw.from)?,
            before: version(raw.before)?,
        };
        match (range.from, range.before) {
            (None, None) => Err(D::Error::custom("`app` names no version")),
            (Some(from), Some(before)) if from >= before => Err(D::Error::custom(format_args!(
                "no version is from {from} and before {before}"
            ))),
            _ => Ok(range),
        }
    }
}

/// For a field that may be left out, but is not `null` if it is there.
fn present<'de, T: DeserializeOwned, D: Deserializer<'de>>(from: D) -> Result<Option<T>, D::Error> {
    T::deserialize(from).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> Result<AppRange, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn a_range_has_a_first_version_a_last_one_or_both() {
        for (json, inside, outside) in [
            (
                r#"{"from": "0.2.0"}"#,
                &["0.2.0", "9.0.0"][..],
                &["0.1.9"][..],
            ),
            (r#"{"before": "0.4.0"}"#, &["0.0.0", "0.3.9"], &["0.4.0"]),
            (
                r#"{"from": "0.2.0", "before": "0.4.0"}"#,
                &["0.2.0", "0.3.0", "0.3.7-beta"],
                &["0.1.0", "0.4.0", "1.0.0"],
            ),
        ] {
            let range = read(json).unwrap();
            for version in inside {
                assert!(range.contains(version.parse().unwrap()), "{version} {json}");
            }
            for version in outside {
                assert!(
                    !range.contains(version.parse().unwrap()),
                    "{version} {json}"
                );
            }
        }
        assert!(AppRange::default().contains("0.0.0".parse().unwrap()));
    }

    #[test]
    fn a_range_that_makes_no_sense_is_refused() {
        for json in [
            "null",
            "{}",
            r#""0.2.0""#,
            r#"{"from": null}"#,
            r#"{"from": null, "before": "0.4.0"}"#,
            r#"{"from": "0.2.0", "before": null}"#,
            r#"{"from": "0.2"}"#,
            r#"{"from": "0.2.0-beta"}"#,
            r#"{"from": "00.2.0"}"#,
            r#"{"from": 2}"#,
            r#"{"from": "0.2.0", "to": "0.3.0"}"#,
            r#"{"from": "0.2.0", "from": "0.1.0"}"#,
            r#"{"from": "0.2.0", "before": "0.2.0"}"#,
        ] {
            assert!(read(json).is_err(), "{json}");
        }
    }
}
