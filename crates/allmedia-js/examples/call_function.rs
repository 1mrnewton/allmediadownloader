//! Loads a script file into a sandbox and calls one of its functions.
//!
//! ```text
//! cargo run -p allmedia-js --example call_function
//! cargo run -p allmedia-js --example call_function -- path/to/script.js name "first argument" ...
//! ```
//!
//! Without arguments it loads `examples/scramble.js` and calls `scramble`.
//! Every argument after the function name is passed to it as a string.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use allmedia_js::{Limits, Sandbox, Value};

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let (path, function, inputs) = match arguments.next() {
        Some(path) => {
            let Some(function) = arguments.next() else {
                eprintln!("usage: call_function [<script.js> <function> [argument ...]]");
                return ExitCode::FAILURE;
            };
            (PathBuf::from(path), function, arguments.collect::<Vec<_>>())
        }
        None => (
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/scramble.js"),
            "scramble".to_owned(),
            vec!["a string to rearrange".to_owned()],
        ),
    };

    // Reading the file is the host's job. The script itself cannot open one.
    let source = match std::fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) => {
            eprintln!("cannot read {}: {error}", path.display());
            return ExitCode::FAILURE;
        }
    };

    match call(&source, &function, &inputs) {
        Ok(value) => {
            println!("{function}({inputs:?}) = {value:?}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn call(source: &str, function: &str, inputs: &[String]) -> Result<Value, allmedia_js::JsError> {
    // A small script gets small limits.
    let limits = Limits {
        memory_bytes: 8 * 1024 * 1024,
        time_per_call: Duration::from_millis(500),
        ..Limits::default()
    };
    let mut sandbox = Sandbox::new(limits)?;
    sandbox.run(source)?;
    let inputs: Vec<Value> = inputs
        .iter()
        .map(|input| Value::from(input.as_str()))
        .collect();
    sandbox.call(function, &inputs)
}
