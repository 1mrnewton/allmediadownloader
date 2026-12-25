//! Picking the backend for an operation.

use std::{fmt, sync::Arc};

use crate::{
    CancelToken, MediaBackend, MediaError, MediaOp, MediaOutput, OpSpec, ProgressSink, Refusal,
    Support, Unsupported,
};

/// Backends in order of preference, and the rule that picks one.
///
/// The first backend that says `Yes` to an operation gets it. Moving an
/// operation from one backend to another is therefore a change inside a
/// backend: the preferred one starts saying `Yes`, and nothing here or in
/// any caller changes.
///
/// A backend that was picked and then fails is not followed by a second
/// try on another one. The operation fails with that backend's error, so
/// the fault is seen and reported, not hidden. A caller that wants the
/// other backend asks for it by name with [`run_on`](Self::run_on).
///
/// ```
/// use std::sync::Arc;
/// use allmedia_media::{
///     BoxFuture, CancelToken, Container, MediaBackend, MediaError, MediaOp, MediaOutput,
///     MediaRouter, OpKind, OpSpec, ProgressSink, Support,
/// };
///
/// /// Knows one trick: MP4 out.
/// struct Mp4Only;
///
/// impl MediaBackend for Mp4Only {
///     fn name(&self) -> &'static str {
///         "mp4-only"
///     }
///
///     fn supports(&self, spec: &OpSpec) -> Support {
///         match spec.out {
///             Container::Mp4 => Support::Yes,
///             other => Support::no(format!("Can't write {other}")),
///         }
///     }
///
///     fn run<'a>(
///         &'a self,
///         _op: MediaOp,
///         _progress: &'a dyn ProgressSink,
///         _cancel: CancelToken,
///     ) -> BoxFuture<'a, Result<MediaOutput, MediaError>> {
///         Box::pin(async { Err(MediaError::backend("mp4-only", "not written yet")) })
///     }
/// }
///
/// let router = MediaRouter::new(vec![Arc::new(Mp4Only)]);
///
/// let mp4 = OpSpec::new(OpKind::Remux, vec![], Container::Mp4);
/// assert_eq!(router.plan(&mp4).map(|backend| backend.name()), Ok("mp4-only"));
///
/// let webm = OpSpec::new(OpKind::Remux, vec![], Container::WebM);
/// let refused = router.plan(&webm).map(|backend| backend.name()).unwrap_err();
/// assert_eq!(refused.refusals[0].reason, "Can't write WebM");
/// ```
#[derive(Clone)]
pub struct MediaRouter {
    backends: Vec<Arc<dyn MediaBackend>>,
    forced: Option<String>,
}

impl MediaRouter {
    /// A router over `backends`, most preferred first.
    ///
    /// Names are expected to be unique. If two backends share one, an
    /// override by that name reaches the first.
    pub fn new(backends: Vec<Arc<dyn MediaBackend>>) -> Self {
        Self {
            backends,
            forced: None,
        }
    }

    /// Limits the router to the backend of this name, for every operation.
    ///
    /// This is the override behind a setting or a command-line option: a
    /// way to test one backend, and a way out when the preferred one has a
    /// bug. With an override set, no other backend is ever asked, so an
    /// operation the named backend refuses is unsupported, and so is every
    /// operation when the router has no backend of that name. The name is
    /// matched without regard to letter case.
    pub fn with_override(mut self, backend: impl Into<String>) -> Self {
        self.forced = Some(backend.into());
        self
    }

    /// Sets or clears the override; see [`with_override`](Self::with_override).
    pub fn set_override(&mut self, backend: Option<String>) {
        self.forced = backend;
    }

    /// The name the router is limited to, if an override is set.
    pub fn backend_override(&self) -> Option<&str> {
        self.forced.as_deref()
    }

    /// The names of the backends, in preference order.
    pub fn names(&self) -> Vec<&'static str> {
        self.backends.iter().map(|backend| backend.name()).collect()
    }

    /// The backend of this name, if the router has one.
    pub fn backend(&self, name: &str) -> Option<&Arc<dyn MediaBackend>> {
        self.backends
            .iter()
            .find(|backend| backend.name().eq_ignore_ascii_case(name))
    }

    /// What every backend says to an operation, in preference order and
    /// whatever the override. For showing which backend handles what.
    pub fn survey(&self, spec: &OpSpec) -> Vec<(&'static str, Support)> {
        self.backends
            .iter()
            .map(|backend| (backend.name(), backend.supports(spec)))
            .collect()
    }

    /// Picks the backend for an operation: the first that says `Yes`, or
    /// the overridden one if an override is set and it says `Yes`.
    ///
    /// Does no I/O (no backend's `supports` does), so it can be asked while
    /// the user is still choosing. When nothing takes the operation, the
    /// [`Unsupported`] holds the reason of every backend that was asked.
    pub fn plan(&self, spec: &OpSpec) -> Result<Arc<dyn MediaBackend>, Unsupported> {
        self.pick(self.forced.as_deref(), spec)
    }

    /// Like [`plan`](Self::plan), limited to the backend of this name for
    /// this one question, whatever the router's own override.
    pub fn plan_on(
        &self,
        backend: &str,
        spec: &OpSpec,
    ) -> Result<Arc<dyn MediaBackend>, Unsupported> {
        self.pick(Some(backend), spec)
    }

    /// Plans the operation and runs it on the backend picked.
    ///
    /// Fails with [`MediaError::Unsupported`] when nothing takes it, and
    /// with [`MediaError::Cancelled`] without starting when `cancel` is
    /// already cancelled. Otherwise the result is the backend's own,
    /// unchanged: when the backend fails, no other backend is tried.
    pub async fn run(
        &self,
        op: MediaOp,
        progress: &dyn ProgressSink,
        cancel: CancelToken,
    ) -> Result<MediaOutput, MediaError> {
        self.start(self.forced.as_deref(), op, progress, cancel)
            .await
    }

    /// Like [`run`](Self::run), limited to the backend of this name for
    /// this one operation, whatever the router's own override. This is how
    /// a caller retries a failed operation on another backend when the user
    /// asks for it.
    pub async fn run_on(
        &self,
        backend: &str,
        op: MediaOp,
        progress: &dyn ProgressSink,
        cancel: CancelToken,
    ) -> Result<MediaOutput, MediaError> {
        self.start(Some(backend), op, progress, cancel).await
    }

    async fn start(
        &self,
        forced: Option<&str>,
        op: MediaOp,
        progress: &dyn ProgressSink,
        cancel: CancelToken,
    ) -> Result<MediaOutput, MediaError> {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled);
        }
        let backend = self.pick(forced, &op.spec())?;
        backend.run(op, progress, cancel).await
    }

    fn pick(
        &self,
        forced: Option<&str>,
        spec: &OpSpec,
    ) -> Result<Arc<dyn MediaBackend>, Unsupported> {
        let asked: &[Arc<dyn MediaBackend>] = match forced {
            None => &self.backends,
            Some(name) => self.backend(name).map_or(&[], std::slice::from_ref),
        };
        let mut refusals = Vec::new();
        for backend in asked {
            match backend.supports(spec) {
                Support::Yes => return Ok(Arc::clone(backend)),
                Support::No { reason } => refusals.push(Refusal {
                    backend: backend.name(),
                    reason,
                }),
            }
        }
        Err(Unsupported {
            spec: spec.clone(),
            refusals,
            forced: forced.map(str::to_owned),
            backends: self.names(),
        })
    }
}

/// Shows the backends by name; a backend itself need not be `Debug`.
impl fmt::Debug for MediaRouter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaRouter")
            .field("backends", &self.names())
            .field("forced", &self.forced)
            .finish()
    }
}
