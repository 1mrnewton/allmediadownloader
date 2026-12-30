//! Listening to the log. There is one for the whole process, so a test that
//! does this is alone in its file, unless the core runs on the test's own
//! thread ([`Warnings::listen_here`]).

use std::{
    fmt::{Debug, Write as _},
    sync::{Arc, Mutex},
};

use tracing::{
    Event, Level, Metadata, Subscriber,
    field::{Field, Visit},
    span,
    subscriber::DefaultGuard,
};

/// Keeps every warning, or more, as one line of `field=value` pairs.
#[derive(Clone)]
pub(crate) struct Warnings {
    lines: Arc<Mutex<Vec<String>>>,
    lowest: Level,
}

impl Warnings {
    pub(crate) fn listen() -> Self {
        let warnings = Self::down_to(Level::WARN);
        tracing::subscriber::set_global_default(warnings.clone()).unwrap();
        warnings
    }

    /// What is written on this thread while the guard is there, down to
    /// `INFO`. For a test with `#[tokio::test]` alone, where everything that
    /// logs is on one thread.
    pub(crate) fn listen_here() -> (Self, DefaultGuard) {
        let warnings = Self::down_to(Level::INFO);
        let guard = tracing::subscriber::set_default(warnings.clone());
        (warnings, guard)
    }

    /// Everything any thread writes from now on, with what the spans are
    /// about, as somebody with `RUST_LOG=trace` would see it.
    pub(crate) fn everything() -> Self {
        let all = Self::down_to(Level::TRACE);
        tracing::subscriber::set_global_default(all.clone()).unwrap();
        all
    }

    fn down_to(lowest: Level) -> Self {
        Self {
            lines: Arc::default(),
            lowest,
        }
    }

    /// The lines there are by now that have this in them.
    pub(crate) fn with(&self, text: &str) -> Vec<String> {
        let lines = self.lines.lock().unwrap();
        let fits = lines.iter().filter(|line| line.contains(text));
        fits.cloned().collect()
    }
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, "{field}={value:?} ");
    }
}

impl Subscriber for Warnings {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= self.lowest
    }

    fn event(&self, event: &Event<'_>) {
        let mut line = Line(String::new());
        event.record(&mut line);
        self.lines.lock().unwrap().push(line.0);
    }

    fn new_span(&self, attributes: &span::Attributes<'_>) -> span::Id {
        if self.lowest == Level::TRACE {
            let mut line = Line(String::new());
            attributes.record(&mut line);
            self.lines.lock().unwrap().push(line.0);
        }
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}
