//! How a running operation says how far it is.

/// How far a running operation is.
///
/// The unit is whichever the backend can honestly give. A backend that
/// knows how much work there is reports a fraction. One that only sees its
/// output grow reports bytes, and the caller shows a size where it would
/// have shown a percentage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Progress {
    /// The share of the work that is done, from 0.0 to 1.0.
    Fraction(f32),
    /// Bytes of output written so far, when the total is not known.
    Bytes(u64),
}

impl Progress {
    /// A fraction kept inside 0.0 to 1.0; a value that is not a number
    /// counts as nothing done.
    pub fn fraction(done: f32) -> Self {
        Self::Fraction(if done.is_nan() {
            0.0
        } else {
            done.clamp(0.0, 1.0)
        })
    }

    /// `done` out of `total` as a fraction. Nothing out of nothing is no
    /// progress yet, not completion.
    pub fn of(done: u64, total: u64) -> Self {
        if total == 0 {
            return Self::Fraction(0.0);
        }
        Self::fraction((done as f64 / total as f64) as f32)
    }
}

/// Where a backend sends progress.
///
/// `report` is called from whichever thread the backend works on, so a sink
/// is `Send + Sync`, and it is called in the middle of the work, so it must
/// return at once: store the value or pass it on, never wait.
///
/// What a backend keeps to:
///
/// - Reports within one run never go backwards.
/// - A few reports a second are enough for a smooth bar; it does not report
///   for every packet.
/// - It need not report 1.0. The run returning `Ok` is the end.
///
/// Any `Fn(Progress) + Send + Sync` closure is a sink, and [`NoProgress`]
/// is one that drops every report.
pub trait ProgressSink: Send + Sync {
    fn report(&self, progress: Progress);
}

impl<F> ProgressSink for F
where
    F: Fn(Progress) + Send + Sync,
{
    fn report(&self, progress: Progress) {
        self(progress);
    }
}

/// A sink for callers that do not show progress.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProgress;

impl ProgressSink for NoProgress {
    fn report(&self, _: Progress) {}
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn fractions_stay_between_nothing_and_everything() {
        assert_eq!(Progress::fraction(0.25), Progress::Fraction(0.25));
        assert_eq!(Progress::fraction(-1.0), Progress::Fraction(0.0));
        assert_eq!(Progress::fraction(7.0), Progress::Fraction(1.0));
        assert_eq!(Progress::fraction(f32::NAN), Progress::Fraction(0.0));
        assert_eq!(Progress::fraction(f32::INFINITY), Progress::Fraction(1.0));
    }

    #[test]
    fn a_fraction_from_counts() {
        assert_eq!(Progress::of(1, 4), Progress::Fraction(0.25));
        assert_eq!(Progress::of(4, 4), Progress::Fraction(1.0));
        assert_eq!(Progress::of(9, 4), Progress::Fraction(1.0));
        assert_eq!(Progress::of(0, 0), Progress::Fraction(0.0));
        assert_eq!(Progress::of(5, 0), Progress::Fraction(0.0));
        assert_eq!(Progress::of(u64::MAX, u64::MAX), Progress::Fraction(1.0));
    }

    #[test]
    fn a_closure_is_a_sink() {
        let seen = Mutex::new(Vec::new());
        let sink = |progress: Progress| seen.lock().expect("lock").push(progress);
        let sink: &dyn ProgressSink = &sink;
        sink.report(Progress::Bytes(10));
        sink.report(Progress::fraction(0.5));
        assert_eq!(
            *seen.lock().expect("lock"),
            [Progress::Bytes(10), Progress::Fraction(0.5)]
        );
    }

    #[test]
    fn a_sink_can_be_called_from_another_thread() {
        let seen = Mutex::new(Vec::new());
        let sink = |progress: Progress| seen.lock().expect("lock").push(progress);
        let sink: &dyn ProgressSink = &sink;
        std::thread::scope(|scope| {
            scope.spawn(|| sink.report(Progress::Bytes(1)));
        });
        NoProgress.report(Progress::Bytes(2));
        assert_eq!(*seen.lock().expect("lock"), [Progress::Bytes(1)]);
    }
}
