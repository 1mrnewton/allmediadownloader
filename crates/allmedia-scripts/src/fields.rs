//! Reading an object a script gave back, field by field. Every mistake is told
//! with its place, such as `media.formats[2].height`.

use std::ops::RangeInclusive;

use allmedia_extract::{ExtractCx, Url, types::Headers};
use allmedia_js::Value;
use allmedia_net::header::{HeaderName, HeaderValue};

use crate::Fault;

/// The most headers of one request or one format.
const MAX_HEADERS: usize = 32;

/// An object, of which each field is taken once. What is left in the end is a
/// field nobody knows.
pub(crate) struct Fields<'a> {
    place: String,
    left: Vec<(&'a str, &'a Value)>,
}

impl<'a> Fields<'a> {
    /// The whole answer.
    pub(crate) fn answer(value: &'a Value) -> Result<Self, Fault> {
        Self::of(value, String::new())
    }

    fn of(value: &'a Value, place: String) -> Result<Self, Fault> {
        let Some(fields) = value.as_object() else {
            let place = if place.is_empty() { "it" } else { &place };
            return Err(Fault::Answer(format!("{place} is not an object")));
        };
        // `null` and `undefined` are the same as nothing.
        let left = fields
            .iter()
            .filter(|(_, value)| !is_nothing(value))
            .map(|(name, value)| (name.as_str(), value))
            .collect();
        Ok(Self { place, left })
    }

    /// The error that `name` is not `what` it should be.
    pub(crate) fn wrong(&self, name: &str, what: &str) -> Fault {
        Fault::Answer(format!("{} is not {what}", self.place_of(name)))
    }

    fn place_of(&self, name: &str) -> String {
        match self.place.as_str() {
            "" => name.into(),
            place => format!("{place}.{name}"),
        }
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.left.iter().any(|(field, _)| *field == name)
    }

    pub(crate) fn take(&mut self, name: &str) -> Option<&'a Value> {
        let at = self.left.iter().position(|(field, _)| *field == name)?;
        Some(self.left.swap_remove(at).1)
    }

    /// The same, for a field that has to be there.
    pub(crate) fn need<T>(&self, name: &str, value: Option<T>) -> Result<T, Fault> {
        value.ok_or_else(|| Fault::Answer(format!("{} is missing", self.place_of(name))))
    }

    fn whole_text(&mut self, name: &str) -> Result<Option<&'a str>, Fault> {
        match self.take(name) {
            None => Ok(None),
            Some(value) => match value.as_str() {
                Some(text) => Ok(Some(text)),
                None => Err(self.wrong(name, "a text")),
            },
        }
    }

    /// A text for people, cut to `most` characters. An empty one is none.
    pub(crate) fn words(&mut self, name: &str, most: usize) -> Result<Option<String>, Fault> {
        let text = self.whole_text(name)?.map(str::trim).unwrap_or_default();
        Ok((!text.is_empty()).then(|| text.chars().take(most).collect()))
    }

    /// A text programs compare. A cut one would be another, so one that is too
    /// long is refused.
    pub(crate) fn name(&mut self, name: &str, most: usize) -> Result<Option<String>, Fault> {
        let good =
            |text: &str| !text.is_empty() && text.len() <= most && !text.contains(char::is_control);
        match self.whole_text(name)? {
            Some(text) if !good(text) => {
                Err(self.wrong(name, &format!("a text of 1 to {most} visible bytes")))
            }
            text => Ok(text.map(str::to_owned)),
        }
    }

    /// A text as it is, for the body of a request.
    pub(crate) fn text(&mut self, name: &str) -> Result<Option<String>, Fault> {
        Ok(self.whole_text(name)?.map(str::to_owned))
    }

    pub(crate) fn link(&mut self, name: &str) -> Result<Option<Url>, Fault> {
        let Some(text) = self.whole_text(name)? else {
            return Ok(None);
        };
        match Url::parse(text) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(Some(url)),
            _ => Err(self.wrong(name, "an http or https link")),
        }
    }

    /// One of the names in `known`.
    pub(crate) fn one_of<T: Copy>(
        &mut self,
        name: &str,
        known: &[(&str, T)],
    ) -> Result<Option<T>, Fault> {
        let Some(text) = self.whole_text(name)? else {
            return Ok(None);
        };
        match known.iter().find(|(known, _)| *known == text) {
            Some((_, value)) => Ok(Some(*value)),
            None => {
                let names: Vec<_> = known.iter().map(|(name, _)| *name).collect();
                Err(self.wrong(name, &format!("one of {}", names.join(", "))))
            }
        }
    }

    pub(crate) fn flag(&mut self, name: &str) -> Result<bool, Fault> {
        match self.take(name) {
            None => Ok(false),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| self.wrong(name, "true or false")),
        }
    }

    pub(crate) fn number(
        &mut self,
        name: &str,
        range: RangeInclusive<f64>,
    ) -> Result<Option<f64>, Fault> {
        match self.take(name) {
            None => Ok(None),
            // `NaN` is in no range.
            Some(value) => match value.as_f64().filter(|number| range.contains(number)) {
                Some(number) => Ok(Some(number)),
                None => {
                    let what = format!("a number from {} to {}", range.start(), range.end());
                    Err(self.wrong(name, &what))
                }
            },
        }
    }

    /// A whole number up to `most`, which a script can count to exactly.
    pub(crate) fn whole(&mut self, name: &str, most: u64) -> Result<Option<u64>, Fault> {
        match self.number(name, 0.0..=most as f64)? {
            Some(number) if number.fract() != 0.0 => Err(self.wrong(name, "a whole number")),
            number => Ok(number.map(|number| number as u64)),
        }
    }

    /// A whole number of pixels or the like.
    pub(crate) fn small(&mut self, name: &str) -> Result<Option<u32>, Fault> {
        let number = self.whole(name, u32::MAX.into())?;
        Ok(number.and_then(|number| number.try_into().ok()))
    }

    /// A list, each entry read by `read` with its place.
    pub(crate) fn list<T, E: From<Fault>>(
        &mut self,
        name: &str,
        read: impl Fn(Fields<'a>) -> Result<T, E>,
    ) -> Result<Vec<T>, E> {
        let Some(value) = self.take(name) else {
            return Ok(Vec::new());
        };
        let Some(items) = value.as_array() else {
            return Err(self.wrong(name, "a list").into());
        };
        let place = self.place_of(name);
        let entries = items.iter().enumerate();
        entries
            .map(|(i, item)| read(Fields::of(item, format!("{place}[{i}]"))?))
            .collect()
    }

    pub(crate) fn object(&mut self, name: &str) -> Result<Option<Fields<'a>>, Fault> {
        let place = self.place_of(name);
        self.take(name)
            .map(|value| Fields::of(value, place))
            .transpose()
    }

    /// [`Fields::object`], for one that has to be there.
    pub(crate) fn inner(&mut self, name: &str) -> Result<Fields<'a>, Fault> {
        let object = self.object(name)?;
        self.need(name, object)
    }

    /// Headers a script may set. `Cookie` is not one: it would take the place
    /// of the user's own. Nor are those that belong to a single connection or
    /// to a part of a file, such as `Host` and `Range`.
    pub(crate) fn headers(&mut self, name: &str) -> Result<Headers, Fault> {
        let Some(mut fields) = self.object(name)? else {
            return Ok(Headers::new());
        };
        if fields.left.len() > MAX_HEADERS {
            return Err(self.wrong(name, &format!("at most {MAX_HEADERS} headers")));
        }
        let mut headers = Headers::new();
        while let Some((header, value)) = fields.left.pop() {
            let same = |other: &String| other.eq_ignore_ascii_case(header);
            let its_own = ExtractCx::forwards(header)
                && !header.eq_ignore_ascii_case("cookie")
                && !headers.keys().any(same);
            let value = value
                .as_str()
                .filter(|value| HeaderValue::from_str(value).is_ok());
            match value {
                Some(value) if its_own && HeaderName::try_from(header).is_ok() => {
                    headers.insert(header.to_owned(), value.to_owned());
                }
                _ => return Err(fields.wrong(header, "a header a script can set")),
            }
        }
        Ok(headers)
    }

    /// The end: nothing may be left.
    pub(crate) fn finish(self) -> Result<(), Fault> {
        match self.left.first() {
            None => Ok(()),
            Some((name, _)) => Err(self.wrong(name, "a field of the contract")),
        }
    }
}

fn is_nothing(value: &Value) -> bool {
    value.is_null() || value.is_undefined()
}

/// The size of a value as the limits count it: the bytes of all names and
/// texts, and 8 for each value.
pub(crate) fn size(value: &Value) -> usize {
    8 + match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items.iter().map(size).sum(),
        Value::Object(fields) => fields
            .iter()
            .map(|(name, value)| name.len() + size(value))
            .sum(),
        _ => 0,
    }
}
