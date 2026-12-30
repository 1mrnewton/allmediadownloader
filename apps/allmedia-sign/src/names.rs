//! Names in a patch file that no extractor reads. The app says nothing about
//! them, so this is where a slip of the pen is found.

use std::fmt;

use allmedia_extractors::patch_names;
use allmedia_patches::Payload;

/// A value that changes nothing, and the one that may have been meant.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Unknown<'a> {
    extractor: &'a str,
    name: &'a str,
    nearest: (&'static str, &'static str),
}

impl fmt::Display for Unknown<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            extractor,
            name,
            nearest: (known, its_name),
        } = self;
        write!(
            f,
            "no extractor reads `{extractor}.{name}`, so it changes nothing. \
             The nearest name is `{known}.{its_name}`."
        )
    }
}

/// Those in `payload`, in its order.
pub(crate) fn unknown(payload: &Payload) -> Vec<Unknown<'_>> {
    let names = payload.names();
    let is_unknown = |name: &(&str, &str)| patch_names().all(|known| known != *name);
    names
        .filter(is_unknown)
        .filter_map(|(extractor, name)| {
            let far = |known: &(&str, &str)| distance(extractor, known.0) + distance(name, known.1);
            Some(Unknown {
                extractor,
                name,
                nearest: patch_names().min_by_key(far)?,
            })
        })
        .collect()
}

/// How many letters have to be put in, taken out or exchanged for others to
/// make `b` of `a`.
fn distance(a: &str, b: &str) -> usize {
    // From the beginning of `a` so far to each beginning of `b`.
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.bytes().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.bytes().enumerate() {
            let exchanged = diagonal + usize::from(x != y);
            diagonal = row[j + 1];
            row[j + 1] = exchanged.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_distance_counts_letters() {
        for (a, b, expected) in [
            ("", "", 0),
            ("", "abc", 3),
            ("query_id", "query_id", 0),
            ("querry_id", "query_id", 1),
            ("query", "query_id", 3),
            ("kitten", "sitting", 3),
            ("X", "x", 1),
        ] {
            assert_eq!(distance(a, b), expected, "{a} {b}");
            assert_eq!(distance(b, a), expected, "{b} {a}");
        }
    }

    #[test]
    fn the_nearest_name_is_the_one_that_was_meant() {
        for (extractor, name, meant) in [
            ("x", "querry_id", ("x", "query_id")),
            ("X", "query_id", ("x", "query_id")),
            ("twitter", "query_id", ("x", "query_id")),
            ("x", "queryId", ("x", "query_id")),
            ("tik_tok", "refer", ("tiktok", "referer")),
            // Of the names that others have, too, the one of this extractor.
            ("github", "api_vers", ("github", "api_version")),
            ("reddit", "api_base", ("reddit", "web_base")),
            ("streaming", "domain", ("streaming", "domains")),
        ] {
            let json = format!(r#"{{"patches": {{"{extractor}": {{"{name}": "1"}}}}}}"#);
            let payload = Payload::parse(json.as_bytes()).unwrap();
            let found = unknown(&payload);
            let nearest: Vec<_> = found.iter().map(|unknown| unknown.nearest).collect();
            assert_eq!(nearest, [meant], "{extractor}.{name}");
        }
    }

    #[test]
    fn every_name_that_is_read_is_known() {
        for (extractor, name) in patch_names() {
            let json = format!(r#"{{"patches": {{"{extractor}": {{"{name}": "1"}}}}}}"#);
            let payload = Payload::parse(json.as_bytes()).unwrap();
            assert_eq!(unknown(&payload), []);
        }
    }
}
