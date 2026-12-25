use std::{collections::HashSet, fmt, marker::PhantomData};

use allmedia_extract::PatchSet;
use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, Visitor},
};
use serde_json::Value;

use crate::Version;

/// The most extractors in a file, and the most values of one extractor.
const MAX_ENTRIES: usize = 256;
/// The longest name of an extractor or a value, in bytes.
const MAX_NAME: usize = 64;
/// The longest text in a value, in bytes.
const MAX_TEXT: usize = 4096;
/// The most entries of a list or an object within a value.
const MAX_ITEMS: usize = 1024;
/// How deep lists and objects are nested within a value.
const MAX_DEPTH: usize = 4;

/// What a patch file says: values for the extractors, and which versions of
/// the app they are for.
///
/// ```
/// use allmedia_patches::Payload;
///
/// let payload = Payload::parse(br#"{
///     "app": {"from": "0.2.0", "before": "0.4.0"},
///     "patches": {"instagram": {"doc_id": "8845758582119845"}}
/// }"#).unwrap();
/// assert!(payload.is_for("0.3.1".parse().unwrap()));
/// assert!(!payload.is_for("0.4.0".parse().unwrap()));
/// assert_eq!(payload.patches().str("instagram", "doc_id", "0"), "8845758582119845");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Payload {
    app: Range,
    patches: PatchSet,
    len: usize,
}

/// `from` is the first version, `before` the first that is too new.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Range {
    from: Option<Version>,
    before: Option<Version>,
}

impl Payload {
    /// Reads the JSON of a patch file.
    ///
    /// It is strict. A field with an unknown name is refused, because it may
    /// be a condition this version does not know to check, or a misspelled
    /// `app`. So is a name that comes twice, of which one would be lost.
    /// Everything has a largest size.
    pub fn parse(json: &[u8]) -> Result<Self, BadPayload> {
        let file: File = serde_json::from_slice(json).map_err(|e| BadPayload(e.to_string()))?;
        let app = match file.app {
            Some(app) => app.range()?,
            None => Range::default(),
        };
        let mut patches = PatchSet::new();
        let mut len = 0;
        for (extractor, values) in file.patches.0 {
            for (name, value) in values.0 {
                check(&value, 0)
                    .map_err(|what| BadPayload(format!("{extractor}.{name} {what}")))?;
                patches.set(&extractor, &name, value);
                len += 1;
            }
        }
        Ok(Self { app, patches, len })
    }

    /// Whether the values are meant for this version of the app.
    pub fn is_for(&self, app: Version) -> bool {
        self.app.from.is_none_or(|from| from <= app)
            && self.app.before.is_none_or(|before| app < before)
    }

    pub fn patches(&self) -> &PatchSet {
        &self.patches
    }

    pub fn into_patches(self) -> PatchSet {
        self.patches
    }

    /// How many values there are, of all extractors.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether there is no value at all. Such a file is valid: it takes back
    /// all that an earlier one said.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Why the JSON of a patch file can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadPayload(String);

impl fmt::Display for BadPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a usable set of patches: {}", self.0)
    }
}

impl std::error::Error for BadPayload {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    app: Option<App>,
    patches: Table<Table<Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct App {
    from: Option<String>,
    before: Option<String>,
}

impl App {
    fn range(self) -> Result<Range, BadPayload> {
        let version = |text: Option<String>| match text {
            None => Ok(None),
            // The three numbers and nothing else, which `parse` alone allows.
            Some(text) => match text.parse::<Version>() {
                Ok(version) if version.to_string() == text => Ok(Some(version)),
                _ => Err(BadPayload(format!("{text:?} is not a version (1.2.3)"))),
            },
        };
        let range = Range {
            from: version(self.from)?,
            before: version(self.before)?,
        };
        match (range.from, range.before) {
            (None, None) => Err(BadPayload("`app` names no version".into())),
            (Some(from), Some(before)) if from >= before => Err(BadPayload(format!(
                "no version is from {from} and before {before}"
            ))),
            _ => Ok(range),
        }
    }
}

/// A JSON object with usable names, none of them twice.
struct Table<T>(Vec<(String, T)>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Table<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(TableVisitor(PhantomData))
    }
}

struct TableVisitor<T>(PhantomData<T>);

impl<'de, T: Deserialize<'de>> Visitor<'de> for TableVisitor<T> {
    type Value = Table<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Table<T>, A::Error> {
        let mut names = HashSet::new();
        let mut entries = Vec::new();
        while let Some(name) = map.next_key::<String>()? {
            if name.is_empty()
                || name.len() > MAX_NAME
                || !name.bytes().all(|b| b.is_ascii_graphic())
            {
                return Err(A::Error::custom(format_args!(
                    "a name has 1 to {MAX_NAME} visible ASCII characters"
                )));
            }
            if entries.len() == MAX_ENTRIES {
                return Err(A::Error::custom(format_args!(
                    "more than {MAX_ENTRIES} names in one object"
                )));
            }
            if !names.insert(name.clone()) {
                return Err(A::Error::custom(format_args!("`{name}` is there twice")));
            }
            entries.push((name, map.next_value()?));
        }
        Ok(Table(entries))
    }
}

/// Whether a value keeps to the limits. If not, says what is wrong with it.
fn check(value: &Value, depth: usize) -> Result<(), String> {
    let text = |text: &str| match text.len() {
        0..=MAX_TEXT => Ok(()),
        _ => Err(format!("has a text of more than {MAX_TEXT} bytes")),
    };
    let nested = |items: usize| match items {
        _ if depth == MAX_DEPTH => Err(format!("is nested more than {MAX_DEPTH} deep")),
        0..=MAX_ITEMS => Ok(()),
        _ => Err(format!("has a list of more than {MAX_ITEMS} entries")),
    };
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
        Value::String(s) => text(s),
        Value::Array(list) => {
            nested(list.len())?;
            list.iter().try_for_each(|item| check(item, depth + 1))
        }
        Value::Object(object) => {
            nested(object.len())?;
            object.iter().try_for_each(|(name, item)| {
                text(name)?;
                check(item, depth + 1)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(json: &Value) -> Result<Payload, BadPayload> {
        Payload::parse(json.to_string().as_bytes())
    }

    fn refused(json: &str) -> String {
        match Payload::parse(json.as_bytes()) {
            Ok(payload) => panic!("accepted {json}: {payload:?}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn values_of_every_type_arrive() {
        let payload = parse(&json!({"patches": {
            "x": {"query_id": "abc", "limit": 5, "on": true},
            "streaming": {"domains": ["a.example", "b.example"]},
        }}))
        .unwrap();
        assert_eq!(payload.len(), 4);
        let patches = payload.into_patches();
        assert_eq!(patches.str("x", "query_id", "0"), "abc");
        assert_eq!(patches.get("x", "limit"), Some(&json!(5)));
        assert_eq!(patches.get("x", "on"), Some(&json!(true)));
        let domains = patches.get("streaming", "domains");
        assert_eq!(domains, Some(&json!(["a.example", "b.example"])));
    }

    #[test]
    fn a_file_may_take_everything_back() {
        let payload = parse(&json!({"patches": {}})).unwrap();
        assert!(payload.is_empty());
        assert_eq!(payload.patches(), &PatchSet::new());
    }

    #[test]
    fn a_file_may_be_for_some_versions_only() {
        for (app, inside, outside) in [
            (
                json!({"from": "0.2.0"}),
                vec!["0.2.0", "9.0.0"],
                vec!["0.1.9"],
            ),
            (
                json!({"before": "0.4.0"}),
                vec!["0.0.0", "0.3.9"],
                vec!["0.4.0"],
            ),
            (
                json!({"from": "0.2.0", "before": "0.4.0"}),
                vec!["0.2.0", "0.3.0", "0.3.7-beta"],
                vec!["0.1.0", "0.4.0", "1.0.0"],
            ),
        ] {
            let payload = parse(&json!({"app": app, "patches": {}})).unwrap();
            for version in inside {
                assert!(payload.is_for(version.parse().unwrap()), "{version} {app}");
            }
            for version in outside {
                assert!(!payload.is_for(version.parse().unwrap()), "{version} {app}");
            }
        }
        let all = parse(&json!({"patches": {}})).unwrap();
        assert!(all.is_for("0.0.0".parse().unwrap()));
    }

    #[test]
    fn versions_that_make_no_sense_are_refused() {
        for app in [
            json!({}),
            json!({"from": "0.2"}),
            json!({"from": "0.2.0-beta"}),
            json!({"from": "00.2.0"}),
            json!({"from": 2}),
            json!({"from": "0.2.0", "to": "0.3.0"}),
            json!({"from": "0.2.0", "before": "0.2.0"}),
        ] {
            assert!(parse(&json!({"app": app, "patches": {}})).is_err(), "{app}");
        }
    }

    #[test]
    fn another_shape_is_refused() {
        for json in [
            "",
            "[]",
            "null",
            "{}",
            r#"{"patches": []}"#,
            r#"{"patches": {"x": "abc"}}"#,
            r#"{"patches": {"x": ["abc"]}}"#,
            r#"{"patches": {}} {}"#,
            r#"{"patches": {}, "apps": {"from": "1.0.0"}}"#,
            // What `PatchSet` reads by itself, without the frame.
            r#"{"x": {"query_id": "abc"}}"#,
        ] {
            refused(json);
        }
        assert!(Payload::parse(b"{\"patches\": {\"x\": {\"a\": \"\xff\"}}}").is_err());
    }

    #[test]
    fn a_name_that_comes_twice_is_refused() {
        let twice = refused(r#"{"patches": {"x": {"a": 1}, "y": {}, "x": {"b": 2}}}"#);
        assert!(twice.contains("`x` is there twice"), "{twice}");
        let twice = refused(r#"{"patches": {"x": {"a": 1, "a": 2}}}"#);
        assert!(twice.contains("`a` is there twice"), "{twice}");
    }

    #[test]
    fn everything_has_a_largest_size() {
        let value = |value: Value| parse(&json!({"patches": {"x": {"a": value}}}));
        let table =
            |len: usize| -> Value { (0..len).map(|i| (i.to_string(), json!({}))).collect() };
        let nested = |depth: usize| (0..depth).fold(json!(1), |inner, _| json!([inner]));

        assert!(value(json!("x".repeat(4096))).is_ok());
        assert!(value(json!("x".repeat(4097))).is_err());
        assert!(value(json!(["x".repeat(4097)])).is_err());
        assert!(value(json!({"x".repeat(4097): 1})).is_err());
        assert!(value(json!(vec![0; 1024])).is_ok());
        assert!(value(json!(vec![0; 1025])).is_err());
        assert!(value(nested(4)).is_ok());
        assert!(value(nested(5)).is_err());

        assert!(parse(&json!({"patches": table(256)})).is_ok());
        assert!(parse(&json!({"patches": table(257)})).is_err());
        assert!(parse(&json!({"patches": {"x": table(256)}})).is_ok());
        assert!(parse(&json!({"patches": {"x": table(257)}})).is_err());

        let named = |name: &str| parse(&json!({"patches": {name: {name: 1}}}));
        assert!(named(&"n".repeat(64)).is_ok());
        for name in ["", " x", "x\n", "é", &"n".repeat(65)] {
            assert!(named(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn a_refusal_names_the_value() {
        let error = parse(&json!({"patches": {"x": {"a": "x".repeat(5000)}}})).unwrap_err();
        assert!(error.to_string().contains("x.a has a text"), "{error}");
    }
}
