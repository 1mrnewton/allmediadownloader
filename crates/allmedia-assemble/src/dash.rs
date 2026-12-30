//! Parts that are tracks of a DASH manifest.

use std::{
    fmt,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use allmedia_net::Net;
use allmedia_stream::{
    BoxFuture, FetchOptions, Fetched, Held, StreamError, StreamRequest,
    dash::{DashManifest, fetch_from, holds},
};

use crate::{
    StreamFetch,
    stream::{Lookup, no_fresh_link},
};

/// A DASH stream, whose tracks are the parts of an assembly.
///
/// The picture and the sound of a DASH stream are tracks of one manifest,
/// and each is a [`Part`](crate::Part) of its own: [`DashStream::track`] is
/// what brings it. The parts share the manifest. It is asked for once, and
/// both go by the same answer: a server may put other adverts into the next
/// one, and then the sound would belong to another film than the picture.
/// When the link runs out, the first part that notices gets a fresh one for
/// both.
///
/// ```no_run
/// # use std::sync::Arc;
/// # use allmedia_assemble::{Assembler, Part};
/// # use allmedia_media::{AudioCodec, Container, StreamDesc, VideoCodec};
/// # use allmedia_stream::StreamRequest;
/// # fn parts(assembler: &Assembler, manifest: allmedia_net::Url) -> Vec<Part> {
/// let request = StreamRequest::new(manifest).identity("video 42");
/// let stream = Arc::new(assembler.dash(request));
/// let picture = StreamDesc::video(VideoCodec::H264).in_container(Container::Mp4);
/// let sound = StreamDesc::audio(AudioCodec::Aac).in_container(Container::Mp4);
/// vec![
///     Part::stream(Arc::new(stream.track("v-1080")), vec![picture]),
///     Part::stream(Arc::new(stream.track("a-128")), vec![sound]),
/// ]
/// # }
/// ```
///
/// # Say what the stream is
///
/// Give the request a [`StreamRequest::identity`], as for
/// [`HlsStream`](crate::HlsStream). One text does for all tracks.
pub struct DashStream {
    net: Net,
    lookup: Option<Arc<Lookup>>,
    current: Mutex<Current>,
    /// Held by the track that reads the manifest or looks the stream up.
    busy: tokio::sync::Mutex<()>,
}

struct Current {
    request: StreamRequest,
    /// What `request` led to, once somebody has asked.
    manifest: Option<DashManifest>,
    /// How many requests there were before this one.
    turn: u64,
}

impl DashStream {
    /// The stream of the manifest at `request.url`.
    pub fn new(net: Net, request: StreamRequest) -> Self {
        Self {
            net,
            lookup: None,
            current: Mutex::new(Current {
                request,
                manifest: None,
                turn: 0,
            }),
            busy: tokio::sync::Mutex::default(),
        }
    }

    /// Uses a manifest that was read from the request a moment ago, so that
    /// it is not asked for again.
    pub fn with_manifest(self, manifest: DashManifest) -> Self {
        self.current().manifest = Some(manifest);
        self
    }

    /// Says how to get a fresh link when this one runs out. A request that
    /// comes without an identity gets the one of the request before it.
    pub fn refresh_with(
        mut self,
        lookup: impl Fn() -> BoxFuture<'static, Result<StreamRequest, StreamError>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.lookup = Some(Arc::new(lookup));
        self
    }

    /// The track with this id: that of its `Representation`.
    pub fn track(self: &Arc<Self>, id: impl Into<String>) -> DashTrack {
        DashTrack {
            stream: Arc::clone(self),
            id: id.into(),
            turn: AtomicU64::new(0),
        }
    }

    fn current(&self) -> MutexGuard<'_, Current> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The request, the manifest it leads to, and the turn they are from.
    async fn read(
        &self,
        options: &FetchOptions,
        turn: &AtomicU64,
    ) -> Result<(StreamRequest, DashManifest), StreamError> {
        let _one_at_a_time = self.busy.lock().await;
        let (request, manifest) = {
            let current = self.current();
            turn.store(current.turn, Ordering::Relaxed);
            (current.request.clone(), current.manifest.clone())
        };
        if let Some(manifest) = manifest {
            return Ok((request, manifest));
        }
        let manifest = DashManifest::read_with(&self.net, &request, options).await?;
        self.current().manifest = Some(manifest.clone());
        Ok((request, manifest))
    }

    /// Gets a fresh link for a track whose last one was of `turn`.
    async fn look_up(&self, turn: u64) -> Result<(), StreamError> {
        let _one_at_a_time = self.busy.lock().await;
        if self.current().turn != turn {
            // Another track was faster.
            return Ok(());
        }
        let lookup = self.lookup.as_ref().ok_or_else(no_fresh_link)?;
        let mut fresh = lookup().await?;
        let mut current = self.current();
        if fresh.identity.is_none() {
            fresh.identity = current.request.identity.take();
        }
        *current = Current {
            request: fresh,
            manifest: None,
            turn: turn + 1,
        };
        Ok(())
    }
}

/// Leaves out the link and the headers, which can be secrets.
impl fmt::Debug for DashStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let current = self.current();
        f.debug_struct("DashStream")
            .field("identity", &current.request.identity)
            .field("is_read", &current.manifest.is_some())
            .field("can_refresh", &self.lookup.is_some())
            .finish_non_exhaustive()
    }
}

/// One track of a [`DashStream`].
#[derive(Debug)]
pub struct DashTrack {
    stream: Arc<DashStream>,
    id: String,
    /// The turn of the request this track was last fetched with.
    turn: AtomicU64,
}

impl StreamFetch for DashTrack {
    fn fetch<'a>(
        &'a self,
        folder: &'a Path,
        options: FetchOptions,
    ) -> BoxFuture<'a, Result<Fetched, StreamError>> {
        Box::pin(async move {
            let (request, manifest) = tokio::select! {
                biased;
                () = options.cancel.cancelled() => return Err(StreamError::Cancelled),
                read = self.stream.read(&options, &self.turn) => read?,
            };
            let net = &self.stream.net;
            fetch_from(net, &request, &manifest, &self.id, folder, &options).await
        })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<(), StreamError>> {
        Box::pin(self.stream.look_up(self.turn.load(Ordering::Relaxed)))
    }

    fn holds<'a>(
        &'a self,
        folder: &'a Path,
        options: FetchOptions,
    ) -> BoxFuture<'a, Result<Held, StreamError>> {
        Box::pin(async move {
            let (request, manifest) = self.stream.read(&options, &self.turn).await?;
            let net = &self.stream.net;
            holds(net, &request, &manifest, &self.id, folder, &options).await
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use allmedia_net::NetConfig;
    use allmedia_stream::Url;

    use super::*;

    fn request(link: &str) -> StreamRequest {
        StreamRequest::new(Url::parse(link).expect("a url")).header("Cookie", "session=abc")
    }

    fn net() -> Net {
        Net::new(&NetConfig::default()).expect("a client")
    }

    #[tokio::test]
    async fn tracks_whose_link_ran_out_together_look_it_up_once() {
        let looks = Arc::new(AtomicUsize::new(0));
        let old = request("https://cdn.example/a.mpd?sig=0").identity("job 1");
        let stream = Arc::new(DashStream::new(net(), old).refresh_with({
            let looks = Arc::clone(&looks);
            move || {
                let look = looks.fetch_add(1, Ordering::Relaxed) + 1;
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    Ok(request(&format!("https://cdn.example/a.mpd?sig={look}")))
                })
            }
        }));
        let (video, sound) = (stream.track("v"), stream.track("a"));
        let (one, other) = tokio::join!(video.refresh(), sound.refresh());
        assert!(one.is_ok() && other.is_ok());
        assert_eq!(looks.load(Ordering::Relaxed), 1);
        assert_eq!(stream.current().request.url.query(), Some("sig=1"));
        assert_eq!(stream.current().request.identity.as_deref(), Some("job 1"));

        // One that has used the fresh link, and was refused again.
        video.turn.store(1, Ordering::Relaxed);
        video.refresh().await.expect("a fresh link");
        assert_eq!(stream.current().request.url.query(), Some("sig=2"));
    }

    #[tokio::test]
    async fn without_a_way_to_look_it_up_the_link_stays_expired() {
        let old = request("https://cdn.example/a.mpd?sig=1");
        let stream = Arc::new(DashStream::new(net(), old.clone()));
        let refreshed = stream.track("v").refresh().await;
        assert!(refreshed.is_err_and(|error| error.is_expired()));
        assert_eq!(stream.current().request, old);
    }

    #[test]
    fn the_debug_form_shows_no_secret() {
        let secret = request("https://cdn.example/a.mpd?sig=s3cr3t");
        let track = Arc::new(DashStream::new(net(), secret)).track("v");
        let printed = format!("{track:?}");
        assert!(
            !printed.contains("s3cr3t") && !printed.contains("abc"),
            "{printed}"
        );
    }
}
