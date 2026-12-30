use std::{collections::HashSet, fmt, marker::PhantomData, sync::Arc};

use allmedia_extract::PatchSet;
use allmedia_signed::Kind;
use serde::{
    Deserialize, Deserializer,
    de::{Error as _, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Number, Value};

use crate::{AppRange, BadPayload, Content, Version};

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
///     "patches": {"x": {"query_id": "2ICDjqPd81tulZcYrtpTuQ"}}
/// }"#).unwrap();
/// assert!(payload.is_for("0.3.1".parse().unwrap()));
/// assert!(!payload.is_for("0.4.0".parse().unwrap()));
/// assert_eq!(payload.patches().str("x", "query_id", "0"), "2ICDjqPd81tulZcYrtpTuQ");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Payload {
    app: AppRange,
    patches: Arc<PatchSet>,
    /// Extractor and name of each value, as in the file.
    names: Vec<(String, String)>,
}

impl Payload {
    /// Reads the JSON of a patch file.
    ///
    /// It is strict. A field with an unknown name is refused, because it may
    /// be a condition this version does not know to check, or a misspelled
    /// `app`. So is a name that comes twice, of which one would be lost.
    /// Everything has a largest size.
    pub fn parse(json: &[u8]) -> Result<Self, BadPayload> {
        let file: File = serde_json::from_slice(json).map_err(|e| bad(e.to_string()))?;
        let mut patches = PatchSet::new();
        let mut names = Vec::new();
        for (extractor, values) in file.patches.0 {
            for (name, Strict(value)) in values.0 {
                check(&value, 0).map_err(|what| bad(format!("{extractor}.{name} {what}")))?;
                patches.set(&extractor, &name, value);
                names.push((extractor.clone(), name));
            }
        }
        Ok(Self {
            app: file.app,
            patches: Arc::new(patches),
            names,
        })
    }

    /// Whether the values are meant for this version of the app.
    pub fn is_for(&self, app: Version) -> bool {
        self.app.contains(app)
    }

    /// The values, for [`ExtractCx::with_patches`](allmedia_extract::ExtractCx).
    pub fn patches(&self) -> &Arc<PatchSet> {
        &self.patches
    }

    /// The id of the extractor and the name of each value, in the order of the
    /// file. Whether an extractor reads such a value is not known here.
    pub fn names(&self) -> impl Iterator<Item = (&str, &str)> {
        let names = self.names.iter();
        names.map(|(extractor, name)| (extractor.as_str(), name.as_str()))
    }

    /// How many values there are, of all extractors.
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether there is no value at all. Such a file is valid: it takes back
    /// all that an earlier one said.
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

impl Content for Payload {
    const KIND: Kind = Kind::Patches;

    fn parse(payload: &[u8]) -> Result<Self, BadPayload> {
        Self::parse(payload)
    }

    fn is_for(&self, app: Version) -> bool {
        self.is_for(app)
    }
}

fn bad(why: String) -> BadPayload {
    BadPayload::new(Kind::Patches, why)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    app: AppRange,
    patches: Table<Table<Strict>>,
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

/// Any value, in which no object has a name twice. `Value` alone would keep
/// the last one and say nothing.
struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictVisitor).map(Self)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        // JSON has no other numbers.
        Ok(Number::from_f64(value).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut list = Vec::new();
        while let Some(Strict(item)) = seq.next_element()? {
            list.push(item);
        }
        Ok(Value::Array(list))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut object = Map::new();
        while let Some(name) = map.next_key::<String>()? {
            if object.contains_key(&name) {
                return Err(A::Error::custom(format_args!(
                    "`{name:.MAX_NAME$}` is there twice"
                )));
            }
            let Strict(value) = map.next_value()?;
            object.insert(name, value);
        }
        Ok(Value::Object(object))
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
        let patches = payload.patches();
        assert_eq!(patches.str("x", "query_id", "0"), "abc");
        assert_eq!(patches.get("x", "limit"), Some(&json!(5)));
        assert_eq!(patches.get("x", "on"), Some(&json!(true)));
        let domains = patches.get("streaming", "domains");
        assert_eq!(domains, Some(&json!(["a.example", "b.example"])));
    }

    #[test]
    fn the_names_come_in_the_order_of_the_file() {
        let json = r#"{"patches": {"x": {"b": 1, "a": 2}, "none": {}, "c": {"a": 3}}}"#;
        let payload = Payload::parse(json.as_bytes()).unwrap();
        let names: Vec<_> = payload.names().collect();
        assert_eq!(names, [("x", "b"), ("x", "a"), ("c", "a")]);
        assert_eq!(payload.len(), 3);
    }

    #[test]
    fn a_file_may_take_everything_back() {
        let payload = parse(&json!({"patches": {}})).unwrap();
        assert!(payload.is_empty());
        assert_eq!(**payload.patches(), PatchSet::new());
    }

    #[test]
    fn a_file_may_be_for_some_versions_only() {
        let app = json!({"from": "0.2.0", "before": "0.4.0"});
        let payload = parse(&json!({"app": app, "patches": {}})).unwrap();
        for (version, inside) in [("0.1.9", false), ("0.2.0", true), ("0.4.0", false)] {
            assert_eq!(payload.is_for(version.parse().unwrap()), inside);
        }
        let all = parse(&json!({"patches": {}})).unwrap();
        assert!(all.is_for("0.0.0".parse().unwrap()));
        // An empty field is not a file for every version.
        for app in [json!(null), json!({}), json!({"from": null})] {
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
        // Also deep within a value.
        for value in [
            r#"{"k": 1, "k": 1}"#,
            r#"[0, {"b": {"k": 1, "l": 2, "k": 3}}]"#,
        ] {
            let twice = refused(&format!(r#"{{"patches": {{"x": {{"a": {value}}}}}}}"#));
            assert!(twice.contains("`k` is there twice"), "{twice}");
        }
        let apart = r#"{"patches": {"x": {"a": [{"k": 1}, {"k": 2, "a": {"k": 3}}]}}}"#;
        assert!(Payload::parse(apart.as_bytes()).is_ok());
    }

    #[test]
    fn a_value_arrives_as_it_is() {
        for value in [
            "null",
            "true",
            "-5",
            "18446744073709551615",
            "1.5",
            "1e3",
            r#""a\"\u00e9""#,
            r#"{"b": [1, -1, {"c": null}], "a": "x"}"#,
        ] {
            let json = format!(r#"{{"patches": {{"x": {{"a": {value}}}}}}}"#);
            let payload = Payload::parse(json.as_bytes()).unwrap();
            let expected: Value = serde_json::from_str(value).unwrap();
            assert_eq!(payload.patches().get("x", "a"), Some(&expected));
        }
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
