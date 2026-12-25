//! Copying values across the sandbox boundary.
//!
//! Reading a value out of the engine can run script code (a getter, for
//! example), so everything here is fallible and nothing here may panic on
//! what a script hands back.

use std::mem::size_of;

use rquickjs::atom::PredefinedAtom;
use rquickjs::object::{Filter, Property};
use rquickjs::{Atom, Ctx, Type};

use crate::Value;
use crate::engine::Watch;

/// How deep arrays and objects may nest. An object that contains itself has
/// no end, and this is where copying it stops.
pub(crate) const MAX_DEPTH: usize = 128;

/// How many items are copied between two looks at the clock.
const ITEMS_PER_CLOCK_CHECK: u32 = 256;

/// Why a value could not be copied.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The engine reported an error; for [`rquickjs::Error::Exception`] the
    /// thrown value is still waiting in the context.
    Engine(rquickjs::Error),
    /// The value has no place in [`Value`].
    Conversion(String),
    /// The copy would be larger than the sandbox's memory limit, or the
    /// engine ran out of memory.
    OutOfMemory,
    /// The call ran out of time while the value was being copied.
    OutOfTime,
    /// The name given to `call` does not name a function.
    NotAFunction(String),
}

impl From<rquickjs::Error> for Failure {
    fn from(error: rquickjs::Error) -> Self {
        Failure::Engine(error)
    }
}

fn refuse<T>(what: &str) -> Result<T, Failure> {
    Err(Failure::Conversion(what.to_owned()))
}

/// What copying one value out of the engine may cost.
///
/// The engine's memory limit does not cover the copy, and a script can
/// describe a value far larger than anything it holds: an array with a
/// length of four billion and nothing in it, or one big string listed a
/// million times. So the copy has a size limit of its own, and it keeps an
/// eye on the clock because it can take long and can run getters.
pub(crate) struct Budget<'a> {
    bytes_left: usize,
    items_until_clock_check: u32,
    watch: &'a Watch,
}

impl<'a> Budget<'a> {
    pub(crate) fn new(bytes: usize, watch: &'a Watch) -> Self {
        Self {
            bytes_left: bytes,
            items_until_clock_check: ITEMS_PER_CLOCK_CHECK,
            watch,
        }
    }

    /// Takes `bytes` out of the budget, or fails if they are not there.
    fn spend(&mut self, bytes: usize) -> Result<(), Failure> {
        self.bytes_left = self
            .bytes_left
            .checked_sub(bytes)
            .ok_or(Failure::OutOfMemory)?;
        Ok(())
    }

    /// Counts one copied item and looks at the clock now and then.
    fn tick(&mut self) -> Result<(), Failure> {
        self.items_until_clock_check -= 1;
        if self.items_until_clock_check == 0 {
            self.items_until_clock_check = ITEMS_PER_CLOCK_CHECK;
            if self.watch.out_of_time() {
                return Err(Failure::OutOfTime);
            }
        }
        Ok(())
    }
}

/// Copies a value out of the engine.
pub(crate) fn from_js(
    value: &rquickjs::Value<'_>,
    budget: &mut Budget<'_>,
) -> Result<Value, Failure> {
    budget.spend(size_of::<Value>())?;
    read(value, budget, 0)
}

/// Copies `value`. The caller has already paid for the `Value` itself; this
/// pays for whatever hangs off it.
fn read(
    value: &rquickjs::Value<'_>,
    budget: &mut Budget<'_>,
    depth: usize,
) -> Result<Value, Failure> {
    if depth > MAX_DEPTH {
        return refuse("arrays and objects nested too deeply, or a value that contains itself");
    }
    budget.tick()?;
    match value.type_of() {
        Type::Uninitialized | Type::Undefined => Ok(Value::Undefined),
        Type::Null => Ok(Value::Null),
        Type::Bool => Ok(value.as_bool().map_or(Value::Undefined, Value::Bool)),
        Type::Int | Type::Float => Ok(value.as_number().map_or(Value::Undefined, Value::Number)),
        Type::String => match value.as_string() {
            Some(text) => read_string(text, budget).map(Value::String),
            None => Ok(Value::Undefined),
        },
        Type::Array => match value.as_array() {
            Some(array) => read_array(array, budget, depth),
            None => Ok(Value::Undefined),
        },
        Type::Object | Type::Exception => match value.as_object() {
            Some(object) => read_object(object, budget, depth),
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

fn read_string(text: &rquickjs::String<'_>, budget: &mut Budget<'_>) -> Result<String, Failure> {
    let text = match text.to_string() {
        Ok(text) => text,
        Err(rquickjs::Error::Utf8(_)) => return refuse("a string with half of a surrogate pair"),
        Err(other) => return Err(Failure::Engine(other)),
    };
    budget.spend(text.len())?;
    Ok(text)
}

fn read_array(
    array: &rquickjs::Array<'_>,
    budget: &mut Budget<'_>,
    depth: usize,
) -> Result<Value, Failure> {
    // The length is only a claim until it is paid for: a script can set it to
    // billions without storing anything.
    let length = array.len();
    budget.spend(
        length
            .checked_mul(size_of::<Value>())
            .ok_or(Failure::OutOfMemory)?,
    )?;
    let mut items = Vec::new();
    items
        .try_reserve_exact(length)
        .map_err(|_| Failure::OutOfMemory)?;
    for index in 0..length {
        let item: rquickjs::Value<'_> = array.get(index)?;
        items.push(read(&item, budget, depth + 1)?);
    }
    Ok(Value::Array(items))
}

fn read_object(
    object: &rquickjs::Object<'_>,
    budget: &mut Budget<'_>,
    depth: usize,
) -> Result<Value, Failure> {
    let keys = object.keys::<rquickjs::Atom<'_>>();
    let count = keys.len();
    budget.spend(
        count
            .checked_mul(size_of::<(String, Value)>())
            .ok_or(Failure::OutOfMemory)?,
    )?;
    let mut properties = Vec::new();
    properties
        .try_reserve_exact(count)
        .map_err(|_| Failure::OutOfMemory)?;
    for key in keys {
        let key = key?;
        let name = match key.to_string() {
            Ok(name) => name,
            Err(rquickjs::Error::Utf8(_)) => {
                return refuse("a property name with half of a surrogate pair");
            }
            Err(other) => return Err(Failure::Engine(other)),
        };
        budget.spend(name.len())?;
        let item: rquickjs::Value<'_> = object.get(key)?;
        properties.push((name, read(&item, budget, depth + 1)?));
    }
    Ok(Value::Object(properties))
}

/// Copies a value into the engine.
///
/// The value comes from our own caller, so there is no size budget here; the
/// engine's memory limit applies to what gets built.
pub(crate) fn to_js<'js>(ctx: &Ctx<'js>, value: &Value) -> Result<rquickjs::Value<'js>, Failure> {
    write(ctx, value, 0)
}

fn write<'js>(
    ctx: &Ctx<'js>,
    value: &Value,
    depth: usize,
) -> Result<rquickjs::Value<'js>, Failure> {
    if depth > MAX_DEPTH {
        return refuse("arrays and objects nested too deeply");
    }
    Ok(match value {
        Value::Undefined => rquickjs::Value::new_undefined(ctx.clone()),
        Value::Null => rquickjs::Value::new_null(ctx.clone()),
        Value::Bool(flag) => rquickjs::Value::new_bool(ctx.clone(), *flag),
        Value::Number(number) => rquickjs::Value::new_number(ctx.clone(), *number),
        Value::String(text) => rquickjs::String::from_str(ctx.clone(), text)?.into_value(),
        Value::Array(items) => {
            let array = rquickjs::Array::new(ctx.clone())?;
            for (index, item) in items.iter().enumerate() {
                array.set(index, write(ctx, item, depth + 1)?)?;
            }
            array.into_value()
        }
        Value::Object(properties) => {
            let object = rquickjs::Object::new(ctx.clone())?;
            for (name, item) in properties {
                // Defined, not assigned: assigning `__proto__` would change
                // the object's prototype instead of making a property.
                let property = Property::from(write(ctx, item, depth + 1)?)
                    .writable()
                    .enumerable()
                    .configurable();
                object.prop(name.as_str(), property)?;
            }
            object.into_value()
        }
    })
}

/// Why a text of a thrown value could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unreadable {
    /// The engine gave up while reading it: it ran out of memory, or it
    /// stopped a getter of the script's with an error no script can catch.
    EngineGaveUp,
    /// A getter of the script's threw something of its own.
    Threw,
}

/// The text of a property, when the property exists and is a string, cut to
/// at most `longest` bytes.
///
/// Never asks the engine to convert anything, so it runs no `toString`. A
/// getter the script defined for the property does run, and it can fail like
/// any other code of the script's; so can the read itself, which needs a
/// little memory in the engine. Whatever a failed read threw is taken out of
/// the context, so nothing is left pending.
pub(crate) fn string_property(
    object: &rquickjs::Object<'_>,
    key: &str,
    longest: usize,
) -> Result<Option<String>, Unreadable> {
    let ctx = object.ctx();
    let value: rquickjs::Value<'_> = object.get(key).map_err(|_| why_unreadable(ctx))?;
    let Some(text) = value.as_string() else {
        return Ok(None);
    };
    match text.to_string() {
        Ok(text) => Ok(Some(clip(text, longest))),
        // Half of a surrogate pair: not text that can be shown.
        Err(rquickjs::Error::Utf8(_)) => Ok(None),
        Err(_) => Err(why_unreadable(ctx)),
    }
}

/// Takes what a failed read left pending in the context and says which kind
/// of failure it was.
fn why_unreadable(ctx: &Ctx<'_>) -> Unreadable {
    if engine_gave_up(&ctx.catch()) {
        Unreadable::EngineGaveUp
    } else {
        Unreadable::Threw
    }
}

/// True when a thrown value is not one a script throws and catches in the
/// ordinary way: an error the engine marks so that no script can catch it,
/// or the bare `null` (or nothing at all) the engine is left with when it
/// has no memory to build an error.
///
/// This looks at the value and reads nothing from it, so it runs none of
/// the script's code.
pub(crate) fn engine_gave_up(thrown: &rquickjs::Value<'_>) -> bool {
    matches!(thrown.type_of(), Type::Null | Type::Uninitialized) || thrown.is_uncatchable_error()
}

/// Whether `object` has a property of its own under `key`, of any kind,
/// without looking at its prototypes. `None` when the engine could not list
/// the object's properties, which takes memory it may not have.
///
/// Not for a proxy: listing a proxy's properties runs the script's code.
pub(crate) fn has_own_property(object: &rquickjs::Object<'_>, key: PredefinedAtom) -> Option<bool> {
    let ctx = object.ctx();
    let wanted = Atom::from_predefined(ctx.clone(), key);
    for own in object.own_keys::<Atom<'_>>(Filter::new().string()) {
        match own {
            Ok(own) if own == wanted => return Some(true),
            Ok(_) => {}
            Err(_) => {
                clear_pending_exception(ctx);
                return None;
            }
        }
    }
    Some(false)
}

/// Cuts `text` to at most `longest` bytes, at a character boundary, and
/// marks the cut. A script chooses the text of its errors, and those end up
/// in logs and on screen.
pub(crate) fn clip(mut text: String, longest: usize) -> String {
    const MARK: &str = "...";
    if text.len() <= longest {
        return text;
    }
    let mut end = longest.saturating_sub(MARK.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(MARK);
    text
}

/// Forgets an exception left pending in the context, if there is one.
pub(crate) fn clear_pending_exception(ctx: &Ctx<'_>) {
    drop(ctx.catch());
}

#[cfg(test)]
mod tests {
    use super::clip;

    #[test]
    fn short_text_is_left_alone() {
        assert_eq!(clip("short".to_owned(), 5), "short");
        assert_eq!(clip(String::new(), 0), "");
    }

    #[test]
    fn long_text_is_cut_and_marked_within_the_bound() {
        assert_eq!(clip("abcdefghij".to_owned(), 8), "abcde...");
        assert_eq!(clip("x".repeat(100_000), 4096).len(), 4096);
    }

    #[test]
    fn the_cut_never_splits_a_character() {
        // Each of these is three bytes long.
        let text = "\u{65e5}\u{672c}\u{8a9e}\u{65e5}\u{672c}\u{8a9e}".to_owned();
        for longest in 3..text.len() {
            let clipped = clip(text.clone(), longest);
            assert!(clipped.len() <= longest, "{longest}: {clipped}");
            assert!(clipped.ends_with("..."), "{longest}: {clipped}");
        }
    }

    #[test]
    fn a_bound_smaller_than_the_mark_still_holds_nothing_of_the_text() {
        assert_eq!(clip("abcdef".to_owned(), 2), "...");
    }
}
