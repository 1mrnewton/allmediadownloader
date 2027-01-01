#![doc = include_str!("../README.md")]
//!
//! # How a run goes
//!
//! 1. The inputs are checked here (`check`): present, whole, of the kind the
//!    operation says, and not protected. ffmpeg would copy half a file or an
//!    encrypted one and call it a success. MPEG-TS and Ogg are read from
//!    beginning to end for this, and of the others the outline. A cancel
//!    ends it.
//! 2. ffmpeg describes them, in a run with no output (`look`). An install
//!    can lack ffprobe, so its messages are read. A second run looks further
//!    when a track of MPEG-TS is empty or missing, for it may start late.
//! 3. The streams of the output are picked and the arguments written
//!    (`plan`), both without touching anything.
//! 4. ffmpeg does the work into a file beside the output (`process`,
//!    `perform`), which is renamed when all is well (`scratch`).

mod check;
mod comment;
mod discovery;
mod encoders;
mod job;
mod kind;
mod language;
mod log;
mod look;
mod names;
mod perform;
mod plan;
mod process;
mod scratch;
mod support;
mod version;

use allmedia_media::{
    BoxFuture, CancelToken, MediaBackend, MediaError, MediaOp, MediaOutput, OpSpec, ProgressSink,
    Support, Unsupported,
};

pub use check::protection;
pub use discovery::{Discovery, PassedOver, Status, Tool};
pub use version::Version;

/// The backend's name, in a router and in errors.
const NAME: &str = "ffmpeg";

/// What the backend says to an operation where there is an ffmpeg with every
/// encoder it uses. Who has none can tell by this whether one would help: the
/// backend itself says no to everything then.
pub fn would_support(spec: &OpSpec) -> Support {
    support::supports(spec, &encoders::Encoders::all())
}

/// The backend. Make one with [`Discovery::run`], or with
/// [`FfmpegBackend::find`] when this machine's usual places will do.
#[derive(Debug, Clone)]
pub struct FfmpegBackend {
    status: Status,
    passed_over: Vec<PassedOver>,
}

impl FfmpegBackend {
    /// Looks for ffmpeg in the usual places; see [`Discovery::run`]. It
    /// starts programs and waits for them.
    pub fn find() -> Self {
        Discovery::new().run()
    }

    /// Which ffmpeg this backend runs, or why it has none.
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// The programs that were tried before one was taken, and what was
    /// wrong with each.
    pub fn passed_over(&self) -> &[PassedOver] {
        &self.passed_over
    }
}

impl MediaBackend for FfmpegBackend {
    fn name(&self) -> &'static str {
        NAME
    }

    fn supports(&self, spec: &OpSpec) -> Support {
        match &self.status {
            Status::Ready(tool) => support::supports(spec, &tool.encoders),
            Status::TooOld(_) => Support::no("Needs a newer ffmpeg"),
            Status::Missing => Support::no("Needs ffmpeg"),
        }
    }

    fn run<'a>(
        &'a self,
        op: MediaOp,
        progress: &'a dyn ProgressSink,
        cancel: CancelToken,
    ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
        Box::pin(async move {
            let spec = op.spec();
            let refuse = |spec, reason: String| {
                Err(MediaError::Unsupported(Unsupported::by(NAME, spec, reason)))
            };
            let tool = match (self.supports(&spec), &self.status) {
                (Support::Yes, Status::Ready(tool)) => tool.clone(),
                (Support::No { reason }, _) => return refuse(spec, reason),
                (Support::Yes, _) => return refuse(spec, "Needs ffmpeg".into()),
            };
            if cancel.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            let work = move |control: &_| perform::perform(&tool, &op, control);
            job::start(work, progress, &cancel)?.await
        })
    }
}
