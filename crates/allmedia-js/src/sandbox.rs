//! The sandbox the rest of the program sees.

use std::fmt;

use crate::engine::Engine;
use crate::{JsError, Limits, Value};

/// An isolated JavaScript engine for running untrusted scripts.
pub struct Sandbox {
    engine: Engine,
    limits: Limits,
}

impl fmt::Debug for Sandbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sandbox")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl Sandbox {
    /// Creates a sandbox with its own engine and its own globals.
    ///
    /// # Errors
    ///
    /// [`JsError::MemoryLimit`] when the engine itself cannot be allocated,
    /// which only happens when the whole process is out of memory.
    pub fn new(limits: Limits) -> Result<Self, JsError> {
        Ok(Self {
            engine: Engine::new(limits)?,
            limits,
        })
    }

    /// The limits this sandbox was created with.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Runs `source` as a script and returns its last value, the way a
    /// console shows the value of what was typed.
    ///
    /// Globals the script defines stay for later calls. The script runs as
    /// ordinary (sloppy) code unless it says `"use strict"` itself.
    ///
    /// # Errors
    ///
    /// Any [`JsError`]. A script whose last value cannot be copied out (a
    /// function, say) fails with [`JsError::Conversion`] even though it ran.
    pub fn eval(&mut self, source: &str) -> Result<Value, JsError> {
        self.engine.eval(source)
    }

    /// Runs `source` as a script and ignores its last value. This is the way
    /// to load a script whose job is to define functions: it cannot fail
    /// because of what the last statement happens to evaluate to.
    ///
    /// # Errors
    ///
    /// Any [`JsError`] except [`JsError::Conversion`].
    pub fn run(&mut self, source: &str) -> Result<(), JsError> {
        self.engine.run(source)
    }

    /// Calls a function an earlier [`eval`](Self::eval) or
    /// [`run`](Self::run) defined at the top level of a script, and returns
    /// what it returns.
    ///
    /// `function_name` is a plain name such as `decode`: ASCII letters,
    /// digits, `_` and `$`, not starting with a digit. It may have been
    /// declared with `function`, `var`, `let`, `const` or `class`. To reach a
    /// method of an object, define a small function that calls it.
    ///
    /// Inside the function `this` is `undefined` in strict code and the
    /// global object otherwise, as for any plain call.
    ///
    /// # Errors
    ///
    /// [`JsError::NotAFunction`] when the name is not such a name or does
    /// not refer to a function, and otherwise any [`JsError`] except
    /// [`JsError::Syntax`].
    pub fn call(&mut self, function_name: &str, arguments: &[Value]) -> Result<Value, JsError> {
        self.engine.call(function_name, arguments)
    }
}
