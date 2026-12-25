//! A sandboxed JavaScript runtime for running small untrusted scripts.

mod error;
mod limits;
mod value;

pub use error::JsError;
pub use limits::Limits;
pub use value::Value;

#[cfg(test)]
mod tests {
    use rquickjs::context::intrinsic::Eval;

    #[test]
    fn the_engine_links_and_runs() {
        let runtime = rquickjs::Runtime::new().expect("runtime");
        let context = rquickjs::Context::custom::<Eval>(&runtime).expect("context");
        let sum: i32 = context.with(|ctx| ctx.eval("1 + 2")).expect("eval");
        assert_eq!(sum, 3);
    }
}
