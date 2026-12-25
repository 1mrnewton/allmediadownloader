//! The router, against fake backends that do no media work.

mod support;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

use allmedia_media::{
    AudioCodec, BoxFuture, CancelToken, Container, Input, MediaBackend, MediaError, MediaOp,
    MediaOutput, MediaRouter, NoProgress, OpKind, OpSpec, Output, Progress, ProgressSink, Refusal,
    StreamDesc, Support, VideoCodec,
};
use support::{PATIENCE, block_on};

/// What a fake backend does when it is run.
enum Does {
    Succeed,
    Fail(&'static str),
    /// Reports each step, then succeeds.
    Report(Vec<Progress>),
    /// Says it has started, then works until it is cancelled.
    WorkUntilCancelled(Mutex<mpsc::Sender<()>>),
}

/// A backend that answers as it is told and counts what happens to it.
struct Fake {
    name: &'static str,
    answer: Box<dyn Fn(&OpSpec) -> Support + Send + Sync>,
    does: Does,
    asked: AtomicUsize,
    runs: AtomicUsize,
    /// The operation it was last run with.
    got: Mutex<Option<MediaOp>>,
}

impl Fake {
    fn answering(
        name: &'static str,
        answer: impl Fn(&OpSpec) -> Support + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            answer: Box::new(answer),
            does: Does::Succeed,
            asked: AtomicUsize::new(0),
            runs: AtomicUsize::new(0),
            got: Mutex::new(None),
        }
    }

    fn yes(name: &'static str) -> Self {
        Self::answering(name, |_| Support::Yes)
    }

    fn no(name: &'static str, reason: &'static str) -> Self {
        Self::answering(name, move |_| Support::no(reason))
    }

    fn doing(mut self, does: Does) -> Arc<Self> {
        self.does = does;
        Arc::new(self)
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }

    fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }
}

impl MediaBackend for Fake {
    fn name(&self) -> &'static str {
        self.name
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        self.asked.fetch_add(1, Ordering::SeqCst);
        (self.answer)(spec)
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async move {
            self.runs.fetch_add(1, Ordering::SeqCst);
            *self.got.lock().expect("lock") = Some(op.clone());
            let done = MediaOutput::of(op.out(), op.spec().inputs);
            match &self.does {
                Does::Succeed => Ok(done),
                Does::Fail(message) => Err(MediaError::backend(self.name, *message)),
                Does::Report(steps) => {
                    for step in steps {
                        progress.report(*step);
                    }
                    Ok(done)
                }
                Does::WorkUntilCancelled(started) => {
                    started
                        .lock()
                        .expect("lock")
                        .send(())
                        .expect("the test is listening");
                    cancel.cancelled().await;
                    Err(MediaError::Cancelled)
                }
            }
        })
    }
}

fn router(backends: &[&Arc<Fake>]) -> MediaRouter {
    MediaRouter::new(
        backends
            .iter()
            .map(|fake| Arc::clone(fake) as Arc<dyn MediaBackend>)
            .collect(),
    )
}

fn vp9_opus() -> Vec<StreamDesc> {
    vec![
        StreamDesc::video(VideoCodec::Vp9).in_container(Container::WebM),
        StreamDesc::audio(AudioCodec::Opus).in_container(Container::WebM),
    ]
}

/// "Can anything merge VP9 and Opus into WebM?"
fn webm() -> OpSpec {
    OpSpec::new(OpKind::Merge, vp9_opus(), Container::WebM)
}

/// The same question as an operation on files (that nothing opens).
fn merge() -> MediaOp {
    let mut streams = vp9_opus().into_iter();
    MediaOp::Merge {
        video: Input::new("/nowhere/v.webm", streams.next().into_iter().collect()),
        audio: vec![Input::new("/nowhere/a.webm", streams.collect())],
        subtitles: vec![],
        out: Output::new("/nowhere/clip.webm", Container::WebM),
    }
}

fn name_of(planned: Result<Arc<dyn MediaBackend>, allmedia_media::Unsupported>) -> &'static str {
    match planned {
        Ok(backend) => backend.name(),
        Err(unsupported) => panic!("nothing took it: {unsupported}"),
    }
}

fn refused(
    planned: Result<Arc<dyn MediaBackend>, allmedia_media::Unsupported>,
) -> allmedia_media::Unsupported {
    match planned {
        Ok(backend) => panic!("{} took it", backend.name()),
        Err(unsupported) => unsupported,
    }
}

fn refusal(backend: &'static str, reason: &str) -> Refusal {
    Refusal {
        backend,
        reason: reason.into(),
    }
}

#[test]
fn the_first_backend_that_says_yes_is_chosen() {
    let first = Arc::new(Fake::yes("first"));
    let second = Arc::new(Fake::yes("second"));
    let router = router(&[&first, &second]);

    assert_eq!(name_of(router.plan(&webm())), "first");
    // Once one says yes, nobody else is asked.
    assert_eq!((first.asked(), second.asked()), (1, 0));
}

#[test]
fn the_order_of_the_backends_decides() {
    let a = Arc::new(Fake::yes("a"));
    let b = Arc::new(Fake::yes("b"));
    assert_eq!(name_of(router(&[&a, &b]).plan(&webm())), "a");
    assert_eq!(name_of(router(&[&b, &a]).plan(&webm())), "b");
}

#[test]
fn a_backend_that_says_no_is_passed_over() {
    let no = Arc::new(Fake::no("no", "Not today"));
    let yes = Arc::new(Fake::yes("yes"));
    let never = Arc::new(Fake::yes("never"));
    let router = router(&[&no, &yes, &never]);

    assert_eq!(name_of(router.plan(&webm())), "yes");
    assert_eq!((no.asked(), yes.asked(), never.asked()), (1, 1, 0));
}

#[test]
fn the_answer_follows_the_shape_of_the_operation() {
    // The preferred backend writes MP4 only; the other one writes anything.
    let mp4_only = Arc::new(Fake::answering("mp4-only", |spec| match spec.out {
        Container::Mp4 => Support::Yes,
        other => Support::no(format!("Can't write {other}")),
    }));
    let anything = Arc::new(Fake::yes("anything"));
    let router = router(&[&mp4_only, &anything]);

    let mp4 = OpSpec::new(OpKind::Merge, vec![], Container::Mp4);
    assert_eq!(name_of(router.plan(&mp4)), "mp4-only");
    assert_eq!(name_of(router.plan(&webm())), "anything");
}

#[test]
fn unsupported_carries_every_backends_reason() {
    let cutlass = Arc::new(Fake::no("cutlass", "WebM isn't built yet"));
    let ffmpeg = Arc::new(Fake::no("ffmpeg", "Needs ffmpeg"));
    let unsupported = refused(router(&[&cutlass, &ffmpeg]).plan(&webm()));

    assert_eq!(
        unsupported.refusals,
        [
            refusal("cutlass", "WebM isn't built yet"),
            refusal("ffmpeg", "Needs ffmpeg"),
        ]
    );
    assert_eq!(unsupported.spec, webm());
    assert_eq!(unsupported.forced, None);
    assert_eq!(unsupported.backends, ["cutlass", "ffmpeg"]);
    assert_eq!(unsupported.unknown_backend(), None);
    assert_eq!(
        unsupported.to_string(),
        "nothing here can merge VP9 (WebM) + Opus (WebM) into WebM \
         (cutlass: WebM isn't built yet; ffmpeg: Needs ffmpeg)"
    );
}

#[test]
fn a_router_without_backends_supports_nothing() {
    let unsupported = refused(MediaRouter::new(vec![]).plan(&webm()));
    assert!(unsupported.refusals.is_empty());
    assert!(unsupported.backends.is_empty());
    assert_eq!(
        unsupported.to_string(),
        "can't merge VP9 (WebM) + Opus (WebM) into WebM: no media backend is set up"
    );
}

#[test]
fn the_override_forces_a_backend() {
    let first = Arc::new(Fake::yes("first"));
    let second = Arc::new(Fake::yes("second"));
    let router = router(&[&first, &second]).with_override("second");

    assert_eq!(router.backend_override(), Some("second"));
    assert_eq!(name_of(router.plan(&webm())), "second");
    // The preferred backend is not even asked.
    assert_eq!((first.asked(), second.asked()), (0, 1));
}

#[test]
fn the_override_ignores_letter_case() {
    let first = Arc::new(Fake::yes("first"));
    let second = Arc::new(Fake::yes("second"));
    let router = router(&[&first, &second]).with_override("Second");
    assert_eq!(name_of(router.plan(&webm())), "second");
}

#[test]
fn the_override_fails_clearly_when_that_backend_says_no() {
    let able = Arc::new(Fake::yes("able"));
    let forced = Arc::new(Fake::no("forced", "Needs ffmpeg"));
    let router = router(&[&able, &forced]).with_override("forced");

    let unsupported = refused(router.plan(&webm()));
    // Only the forced backend was asked, and nothing fell back to the other.
    assert_eq!(unsupported.refusals, [refusal("forced", "Needs ffmpeg")]);
    assert_eq!(unsupported.forced.as_deref(), Some("forced"));
    assert_eq!(unsupported.unknown_backend(), None);
    assert_eq!((able.asked(), forced.asked()), (0, 1));
    assert_eq!(
        unsupported.to_string(),
        "the forced backend can't merge VP9 (WebM) + Opus (WebM) into WebM: Needs ffmpeg"
    );
}

#[test]
fn the_override_fails_clearly_when_that_backend_does_not_exist() {
    let able = Arc::new(Fake::yes("able"));
    let other = Arc::new(Fake::yes("other"));
    let router = router(&[&able, &other]).with_override("gstreamer");

    let unsupported = refused(router.plan(&webm()));
    assert!(unsupported.refusals.is_empty());
    assert_eq!(unsupported.forced.as_deref(), Some("gstreamer"));
    assert_eq!(unsupported.unknown_backend(), Some("gstreamer"));
    assert_eq!(unsupported.backends, ["able", "other"]);
    assert_eq!((able.asked(), other.asked()), (0, 0));
    assert_eq!(
        unsupported.to_string(),
        "can't merge VP9 (WebM) + Opus (WebM) into WebM: \
         there is no media backend named \"gstreamer\" (available: able, other)"
    );
}

#[test]
fn the_override_can_be_set_and_cleared() {
    let first = Arc::new(Fake::yes("first"));
    let second = Arc::new(Fake::yes("second"));
    let mut router = router(&[&first, &second]);
    assert_eq!(router.backend_override(), None);

    router.set_override(Some("second".into()));
    assert_eq!(name_of(router.plan(&webm())), "second");

    router.set_override(None);
    assert_eq!(router.backend_override(), None);
    assert_eq!(name_of(router.plan(&webm())), "first");
}

#[test]
fn one_question_can_be_put_to_one_backend() {
    let first = Arc::new(Fake::yes("first"));
    let second = Arc::new(Fake::no("second", "Not this"));
    let plain = router(&[&first, &second]);

    assert_eq!(name_of(plain.plan_on("first", &webm())), "first");
    let unsupported = refused(plain.plan_on("second", &webm()));
    assert_eq!(unsupported.refusals, [refusal("second", "Not this")]);
    assert_eq!(unsupported.forced.as_deref(), Some("second"));
    assert_eq!(
        refused(plain.plan_on("third", &webm())).unknown_backend(),
        Some("third")
    );
    // The router itself is not changed by it.
    assert_eq!(plain.backend_override(), None);
    assert_eq!(name_of(plain.plan(&webm())), "first");

    // And it wins over the router's own override.
    let limited = plain.with_override("second");
    assert_eq!(name_of(limited.plan_on("first", &webm())), "first");
}

#[test]
fn the_survey_asks_everyone_whatever_the_override() {
    let yes = Arc::new(Fake::yes("yes"));
    let no = Arc::new(Fake::no("no", "Not this"));
    let router = router(&[&yes, &no]).with_override("yes");
    assert_eq!(
        router.survey(&webm()),
        [("yes", Support::Yes), ("no", Support::no("Not this"))]
    );
}

#[test]
fn the_router_knows_its_backends_by_name() {
    let first = Arc::new(Fake::yes("first"));
    let second = Arc::new(Fake::yes("second"));
    let router = router(&[&first, &second]);

    assert_eq!(router.names(), ["first", "second"]);
    assert_eq!(router.backend("second").map(|b| b.name()), Some("second"));
    assert_eq!(router.backend("SECOND").map(|b| b.name()), Some("second"));
    assert!(router.backend("third").is_none());
    assert_eq!(
        format!("{router:?}"),
        r#"MediaRouter { backends: ["first", "second"], forced: None }"#
    );
}

#[test]
fn run_uses_the_backend_plan_picks() {
    let no = Arc::new(Fake::no("no", "Not this"));
    let first = Arc::new(Fake::yes("first"));
    let second = Arc::new(Fake::yes("second"));
    let router = router(&[&no, &first, &second]);

    let done = block_on(router.run(merge(), &NoProgress, CancelToken::new())).expect("runs");
    assert_eq!(
        done,
        MediaOutput::new("/nowhere/clip.webm", Container::WebM, vp9_opus())
    );
    assert_eq!((no.runs(), first.runs(), second.runs()), (0, 1, 0));
    // The backend got the operation as it was given.
    assert_eq!(*first.got.lock().expect("lock"), Some(merge()));
}

#[test]
fn a_failing_backends_error_comes_through_and_no_other_backend_is_run() {
    let broken = Fake::yes("broken").doing(Does::Fail("moov atom not written"));
    let spare = Arc::new(Fake::yes("spare"));
    let router = router(&[&broken, &spare]);

    let error = block_on(router.run(merge(), &NoProgress, CancelToken::new()))
        .expect_err("the chosen backend fails");
    assert!(
        matches!(
            &error,
            MediaError::Backend { backend: "broken", message } if message == "moov atom not written"
        ),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "broken failed: moov atom not written");
    // No silent fallback: the spare was neither asked nor run.
    assert_eq!((broken.runs(), spare.runs()), (1, 0));
    assert_eq!(spare.asked(), 0);
}

#[test]
fn a_failed_operation_can_be_retried_on_a_named_backend() {
    let broken = Fake::yes("broken").doing(Does::Fail("bug"));
    let spare = Arc::new(Fake::yes("spare"));
    let router = router(&[&broken, &spare]);

    assert!(block_on(router.run(merge(), &NoProgress, CancelToken::new())).is_err());
    let done = block_on(router.run_on("spare", merge(), &NoProgress, CancelToken::new()));
    assert!(done.is_ok(), "{done:?}");
    assert_eq!((broken.runs(), spare.runs()), (1, 1));
}

#[test]
fn run_fails_with_every_reason_when_nothing_takes_the_operation() {
    let cutlass = Arc::new(Fake::no("cutlass", "WebM isn't built yet"));
    let ffmpeg = Arc::new(Fake::no("ffmpeg", "Needs ffmpeg"));
    let router = router(&[&cutlass, &ffmpeg]);

    let error = block_on(router.run(merge(), &NoProgress, CancelToken::new()))
        .expect_err("nothing takes it");
    let MediaError::Unsupported(unsupported) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        unsupported.refusals,
        [
            refusal("cutlass", "WebM isn't built yet"),
            refusal("ffmpeg", "Needs ffmpeg"),
        ]
    );
    assert_eq!(unsupported.spec, merge().spec());
    assert_eq!((cutlass.runs(), ffmpeg.runs()), (0, 0));
}

#[test]
fn run_respects_the_override() {
    let first = Arc::new(Fake::yes("first"));
    let second = Arc::new(Fake::yes("second"));
    let unable = Arc::new(Fake::no("unable", "Not this"));
    let all = router(&[&first, &second, &unable]);

    let forced = all.clone().with_override("second");
    assert!(block_on(forced.run(merge(), &NoProgress, CancelToken::new())).is_ok());
    assert_eq!((first.runs(), second.runs()), (0, 1));

    // Forced onto a backend that says no: nothing runs, nothing falls back.
    let stuck = all.clone().with_override("unable");
    let error = block_on(stuck.run(merge(), &NoProgress, CancelToken::new()))
        .expect_err("the forced backend says no");
    assert!(
        matches!(&error, MediaError::Unsupported(u) if u.refusals == [refusal("unable", "Not this")]),
        "{error:?}"
    );

    // Forced onto a backend that is not there.
    let lost = all.with_override("missing");
    let error = block_on(lost.run(merge(), &NoProgress, CancelToken::new()))
        .expect_err("there is no such backend");
    assert!(
        matches!(&error, MediaError::Unsupported(u) if u.unknown_backend() == Some("missing")),
        "{error:?}"
    );
    assert_eq!((first.runs(), second.runs(), unable.runs()), (0, 1, 0));
}

#[test]
fn progress_reaches_the_sink() {
    let steps = vec![
        Progress::Bytes(1_000),
        Progress::Fraction(0.25),
        Progress::Fraction(0.75),
        Progress::Fraction(1.0),
    ];
    let reporter = Fake::yes("reporter").doing(Does::Report(steps.clone()));
    let router = router(&[&reporter]);

    let seen = Mutex::new(Vec::new());
    let sink = |progress: Progress| seen.lock().expect("lock").push(progress);
    block_on(router.run(merge(), &sink, CancelToken::new())).expect("runs");

    assert_eq!(*seen.lock().expect("lock"), steps);
}

#[test]
fn cancel_stops_a_running_backend() {
    let (started, has_started) = mpsc::channel();
    let worker = Fake::yes("worker").doing(Does::WorkUntilCancelled(Mutex::new(started)));
    let router = router(&[&worker]);
    let cancel = CancelToken::new();

    thread::scope(|scope| {
        let (finished, has_finished) = mpsc::channel();
        let running = cancel.clone();
        let router = &router;
        scope.spawn(move || {
            let result = block_on(router.run(merge(), &NoProgress, running));
            finished.send(result).expect("the test is listening");
        });

        // The backend is in the middle of its work, and stays there.
        has_started
            .recv_timeout(PATIENCE)
            .expect("the backend starts");
        assert!(has_finished.try_recv().is_err());

        cancel.cancel();
        let result = has_finished
            .recv_timeout(PATIENCE)
            .expect("the backend stops");
        assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    });
    assert_eq!(worker.runs(), 1);
}

#[test]
fn an_operation_cancelled_before_it_starts_is_never_run() {
    let ready = Arc::new(Fake::yes("ready"));
    let router = router(&[&ready]);
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = block_on(router.run(merge(), &NoProgress, cancel));
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");
    assert_eq!(ready.runs(), 0);
}

#[test]
fn a_run_can_move_to_another_thread() {
    fn sendable<T: Send>(value: T) -> T {
        value
    }
    let ready = Arc::new(Fake::yes("ready"));
    let router = router(&[&ready]);
    let run = sendable(router.run(merge(), &NoProgress, CancelToken::new()));
    assert!(block_on(run).is_ok());
    let run = sendable(router.run_on("ready", merge(), &NoProgress, CancelToken::new()));
    assert!(block_on(run).is_ok());
}

#[test]
fn what_crosses_threads_can() {
    fn shareable<T: Send + Sync>() {}
    fn sendable<T: Send>() {}
    // A router is shared by every job; a token is cancelled from the UI.
    shareable::<MediaRouter>();
    shareable::<CancelToken>();
    shareable::<MediaOp>();
    shareable::<OpSpec>();
    shareable::<MediaOutput>();
    shareable::<MediaError>();
    shareable::<allmedia_media::Unsupported>();
    sendable::<allmedia_media::Cancelled>();
    sendable::<BoxFuture<'static, Result<MediaOutput, MediaError>>>();
}
