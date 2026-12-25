//! The values that cross the sandbox boundary.

/// A JavaScript value, copied out of (or into) a sandbox.
///
/// It is plain data: nothing in it points back into the engine, so it can be
/// kept, cloned and sent to other threads after the sandbox is gone.
///
/// What has no place here cannot cross the boundary: functions, symbols,
/// big integers, promises and proxies are refused with
/// [`JsError::Conversion`](crate::JsError::Conversion), and so is anything
/// nested more than 128 levels deep.
///
/// # Numbers
///
/// Every JavaScript number is an `f64`, as in the language itself. Whole
/// numbers are exact up to 2^53; beyond that they lose precision exactly as
/// they do in a script. `NaN`, the infinities and negative zero cross the
/// boundary unchanged. Because `NaN != NaN`, two values that hold `NaN` do
/// not compare equal with `==`.
///
/// # Strings
///
/// A Rust string is always valid Unicode. A JavaScript string may hold half
/// of a surrogate pair on its own; such a string is refused rather than
/// silently repaired.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A string.
    String(String),
    /// An array. A hole in a JavaScript array arrives as [`Value::Undefined`].
    Array(Vec<Value>),
    /// An object, as its own enumerable string-keyed properties in the order
    /// the engine lists them (whole-number keys first, then the rest in the
    /// order they were added). Getters are read. Inherited properties are
    /// not copied, so an instance of a class arrives as its fields, and an
    /// object that keeps its content out of sight (a `Date`, a `Map`, a
    /// regular expression) arrives empty: a script should turn those into
    /// strings or arrays itself.
    ///
    /// Going in, each pair becomes an ordinary property, also one named
    /// `__proto__`, and a key that appears twice keeps its last value.
    Object(Vec<(String, Value)>),
}

impl Value {
    /// True for `undefined`.
    #[must_use]
    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    /// True for `null`.
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The boolean, if this is one.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// The number, if this is one.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(value) => Some(*value),
            _ => None,
        }
    }

    /// The text, if this is a string.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(value) => Some(value),
            _ => None,
        }
    }

    /// The elements, if this is an array.
    #[must_use]
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The properties, if this is an object.
    #[must_use]
    pub fn as_object(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Object(properties) => Some(properties),
            _ => None,
        }
    }

    /// The property `key` of an object. `None` when this is not an object or
    /// has no such property.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_object()?
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Value::Bool(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Value::Number(value)
    }
}

impl From<i32> for Value {
    fn from(value: i32) -> Self {
        Value::Number(f64::from(value))
    }
}

impl From<u32> for Value {
    fn from(value: u32) -> Self {
        Value::Number(f64::from(value))
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::String(value.to_owned())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::String(value)
    }
}

impl From<Vec<Value>> for Value {
    fn from(items: Vec<Value>) -> Self {
        Value::Array(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessors_return_the_matching_kind_only() {
        assert!(Value::Undefined.is_undefined());
        assert!(Value::Null.is_null());
        assert_eq!(Value::from(true).as_bool(), Some(true));
        assert_eq!(Value::from(1.5).as_f64(), Some(1.5));
        assert_eq!(Value::from(7).as_f64(), Some(7.0));
        assert_eq!(Value::from(7u32).as_f64(), Some(7.0));
        assert_eq!(Value::from("a").as_str(), Some("a"));
        assert_eq!(Value::from(String::from("b")).as_str(), Some("b"));
        assert_eq!(
            Value::from(vec![Value::Null]).as_array(),
            Some(&[Value::Null][..])
        );

        assert_eq!(Value::from("a").as_f64(), None);
        assert_eq!(Value::from(1.0).as_str(), None);
        assert_eq!(Value::Null.as_bool(), None);
        assert_eq!(Value::Null.as_array(), None);
        assert_eq!(Value::Null.as_object(), None);
    }

    #[test]
    fn get_reads_an_object_property_and_prefers_the_last_duplicate() {
        let object = Value::Object(vec![
            ("a".to_owned(), Value::from(1)),
            ("b".to_owned(), Value::from(2)),
            ("a".to_owned(), Value::from(3)),
        ]);
        assert_eq!(object.get("a"), Some(&Value::from(3)));
        assert_eq!(object.get("b"), Some(&Value::from(2)));
        assert_eq!(object.get("c"), None);
        assert_eq!(Value::from("text").get("a"), None);
    }

    #[test]
    fn nan_is_not_equal_to_itself() {
        assert_ne!(Value::Number(f64::NAN), Value::Number(f64::NAN));
    }
}
