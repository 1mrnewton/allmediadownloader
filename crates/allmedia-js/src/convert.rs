//! Copying values across the sandbox boundary.
//!
//! Reading a value out of the engine can run script code (a getter, for
//! example), so everything here is fallible and nothing here may panic on
//! what a script hands back.

use rquickjs::{Ctx, Type};

use crate::Value;

/// How deep arrays and objects may nest. An object that contains itself has
/// no end, and this is where copying it stops.
pub(crate) const MAX_DEPTH: usize = 128;

/// Why a value could not be copied.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The engine reported an error; for [`rquickjs::Error::Exception`] the
    /// thrown value is still waiting in the context.
    Engine(rquickjs::Error),
    /// The value has no place in [`Value`].
    Conversion(String),
}

impl From<rquickjs::Error> for Failure {
    fn from(error: rquickjs::Error) -> Self {
        Failure::Engine(error)
    }
}

fn refuse<T>(what: &str) -> Result<T, Failure> {
    Err(Failure::Conversion(what.to_owned()))
}

/// Copies a value out of the engine.
pub(crate) fn from_js(value: &rquickjs::Value<'_>) -> Result<Value, Failure> {
    read(value, 0)
}

fn read(value: &rquickjs::Value<'_>, depth: usize) -> Result<Value, Failure> {
    if depth > MAX_DEPTH {
        return refuse("arrays and objects nested too deeply, or a value that contains itself");
    }
    match value.type_of() {
        Type::Uninitialized | Type::Undefined => Ok(Value::Undefined),
        Type::Null => Ok(Value::Null),
        Type::Bool => Ok(value.as_bool().map_or(Value::Undefined, Value::Bool)),
        Type::Int | Type::Float => Ok(value.as_number().map_or(Value::Undefined, Value::Number)),
        Type::String => match value.as_string() {
            Some(text) => read_string(text).map(Value::String),
            None => Ok(Value::Undefined),
        },
        Type::Array => match value.as_array() {
            Some(array) => read_array(array, depth),
            None => Ok(Value::Undefined),
        },
        Type::Object | Type::Exception => match value.as_object() {
            Some(object) => read_object(object, depth),
            None => Ok(Value::Undefined),
        },
        Type::Function | Type::Constructor => refuse("a function"),
        Type::Symbol => refuse("a symbol"),
        Type::BigInt => refuse("a big integer"),
        Type::Promise => refuse("a promise (the sandbox has no event loop to wait on)"),
        Type::Proxy => refuse("a proxy"),
        Type::Module | Type::Unknown => refuse("a value of a kind the sandbox does not know"),
    }
}

fn read_string(text: &rquickjs::String<'_>) -> Result<String, Failure> {
    match text.to_string() {
        Ok(text) => Ok(text),
        Err(rquickjs::Error::Utf8(_)) => refuse("a string with half of a surrogate pair"),
        Err(other) => Err(Failure::Engine(other)),
    }
}

fn read_array(array: &rquickjs::Array<'_>, depth: usize) -> Result<Value, Failure> {
    let length = array.len();
    let mut items = Vec::new();
    for index in 0..length {
        let item: rquickjs::Value<'_> = array.get(index)?;
        items.push(read(&item, depth + 1)?);
    }
    Ok(Value::Array(items))
}

fn read_object(object: &rquickjs::Object<'_>, depth: usize) -> Result<Value, Failure> {
    let mut properties = Vec::new();
    for key in object.keys::<rquickjs::Atom<'_>>() {
        let key = key?;
        let name = match key.to_string() {
            Ok(name) => name,
            Err(rquickjs::Error::Utf8(_)) => {
                return refuse("a property name with half of a surrogate pair");
            }
            Err(other) => return Err(Failure::Engine(other)),
        };
        let item: rquickjs::Value<'_> = object.get(key)?;
        properties.push((name, read(&item, depth + 1)?));
    }
    Ok(Value::Object(properties))
}

/// The text of a property, when the property exists and is a string. Never
/// asks the engine to convert anything, so it runs no `toString`.
pub(crate) fn string_property(object: &rquickjs::Object<'_>, key: &str) -> Option<String> {
    let value: rquickjs::Value<'_> = object.get(key).ok()?;
    value.as_string()?.to_string().ok()
}

/// Forgets an exception left pending in the context, if there is one.
pub(crate) fn clear_pending_exception(ctx: &Ctx<'_>) {
    drop(ctx.catch());
}
