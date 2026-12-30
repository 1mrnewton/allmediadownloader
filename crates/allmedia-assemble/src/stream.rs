//! Parts that come in pieces.

use std::{
    fmt,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use allmedia_net::Net;
use allmedia_stream::{
    BoxFuture, Decryptor, FetchOptions, Fetched, Held, StreamError, StreamRequest, fetch, holds,
};

/// Brings the pieces of one stream into a folder.
///
/// This is where a kind of stream plugs in. [`HlsStream`] is one, and a
/// [`DashTrack`](crate::DashTrack) another.
///
/// What an implementation keeps to, as [`allmedia_stream::fetch`] does:
///
/// - The folder is the stream's own, and holds the progress. A fetch into a
///   folder an earlier one left asks only for what is missing. How it knows
///   that a piece is still the right one is its own affair, but links that
///   were signed anew must not make it start over: see [`HlsStream`].
/// - Every file it names in [`Fetched`] is inside the folder.
/// - [`Fetched::periods`] is empty unless the times in the pieces can be
///   told to belong with those of another part.
/// - It stops promptly when [`FetchOptions::cancel`] is used, returns
///   [`StreamError::Cancelled`] once nothing touches the folder any more,
///   and keeps the complete pieces.
/// - What the folder has can be told by [`allmedia_stream::kept`]: a start
///   after a crash goes by it.
/// - Every request waits for one of [`FetchOptions::connections`], and
///   [`FetchOptions::room`] is asked before the first piece.
/// - A folder that a fetch before it still holds is waited for, as long as
///   [`FetchOptions::folder_wait`] says. [`StreamError::Busy`] is final.
/// - Every byte goes through [`FetchOptions::throttle`], and progress to
///   [`FetchOptions::progress`].
pub trait StreamFetch: Send + Sync + fmt::Debug {
    /// Downloads every piece that is missing in `folder`.
    fn fetch<'a>(
        &'a self,
        folder: &'a Path,
        options: FetchOptions,
    ) -> BoxFuture<'a, Result<Fetched, StreamError>>;

    /// Gets a fresh link after [`StreamError::Expired`]. The next
    /// [`fetch`](Self::fetch) uses it. The future is dropped when the
    /// assembly is paused.
    ///
    /// The default has no way to get one. Any `Expired` returned here means
    /// the same, and the assembly then reports the error of the fetch.
    fn refresh(&self) -> BoxFuture<'_, Result<(), StreamError>> {
        Box::pin(async { Err(no_fresh_link()) })
    }

    /// Whether the pieces in `folder` are this stream's, by what is in them:
    /// what [`allmedia_stream::holds`] tells. Changes nothing.
    ///
    /// The default can't tell, and so says that they are of another stream.
    fn holds<'a>(
        &'a self,
        folder: &'a Path,
        options: FetchOptions,
    ) -> BoxFuture<'a, Result<Held, StreamError>> {
        let _ = (folder, options);
        Box::pin(async { Ok(Held::Another) })
    }
}

/// Said when there is no way to get a fresh link.
pub(crate) fn no_fresh_link() -> StreamError {
    StreamError::Expired {
        piece: None,
        status: 0,
        answer: None,
    }
}

/// Looks a stream up again: returns the request with a fresh link.
pub(crate) type Lookup =
    dyn Fn() -> BoxFuture<'static, Result<StreamRequest, StreamError>> + Send + Sync + 'static;

/// An HLS stream, fetched with [`allmedia_stream::fetch`].
///
/// # Say what the stream is
///
/// Give the request a [`StreamRequest::identity`]: a text that stays the
/// same for this stream at this quality, such as `job 42, format hls-720`,
/// and is never used for another. Many sites sign their links anew at every
/// look, and without that text a piece under a new link counts as another
/// piece. Then a fresh link, or a start after a pause, downloads the whole
/// stream again.
pub struct HlsStream {
    net: Net,
    request: Mutex<StreamRequest>,
    lookup: Option<Arc<Lookup>>,
    decryptor: Option<Arc<dyn Decryptor>>,
    bandwidth: Option<u64>,
}

impl HlsStream {
    /// The stream of the media playlist at `request.url`.
    pub fn new(net: Net, request: StreamRequest) -> Self {
        Self {
            net,
            request: Mutex::new(request),
            lookup: None,
            decryptor: None,
            bandwidth: None,
        }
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

    /// Decrypts this stream with `decryptor`, instead of the one in
    /// [`AssemblyOptions::streams`](crate::AssemblyOptions::streams).
    pub fn decrypt_with(mut self, decryptor: Arc<dyn Decryptor>) -> Self {
        self.decryptor = Some(decryptor);
        self
    }

    /// What the master playlist or the site says about this quality, in bits
    /// per second, the average if it is known. The disk is asked for room by it
    /// until something is there to measure, and the size is estimated with it
    /// from then on.
    pub fn with_bandwidth(mut self, bits: Option<u64>) -> Self {
        self.bandwidth = bits;
        self
    }

    /// The assembly's `options`, with what is this stream's own.
    fn options(&self, mut options: FetchOptions) -> FetchOptions {
        if self.decryptor.is_some() {
            options.decryptor.clone_from(&self.decryptor);
        }
        options.bandwidth = self.bandwidth.or(options.bandwidth);
        options
    }

    fn request(&self) -> StreamRequest {
        self.request
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl StreamFetch for HlsStream {
    fn fetch<'a>(
        &'a self,
        folder: &'a Path,
        options: FetchOptions,
    ) -> BoxFuture<'a, Result<Fetched, StreamError>> {
        let options = self.options(options);
        Box::pin(async move { fetch(&self.net, &self.request(), folder, &options).await })
    }

    fn refresh(&self) -> BoxFuture<'_, Result<(), StreamError>> {
        Box::pin(async move {
            let lookup = self.lookup.as_ref().ok_or_else(no_fresh_link)?;
            let mut fresh = lookup().await?;
            let mut request = self.request.lock().unwrap_or_else(PoisonError::into_inner);
            if fresh.identity.is_none() {
                fresh.identity = request.identity.take();
            }
            *request = fresh;
            Ok(())
        })
    }

    fn holds<'a>(
        &'a self,
        folder: &'a Path,
        options: FetchOptions,
    ) -> BoxFuture<'a, Result<Held, StreamError>> {
        let options = self.options(options);
        Box::pin(async move { holds(&self.net, &self.request(), folder, &options).await })
    }
}

/// Leaves out the link and the headers, which can be secrets.
impl fmt::Debug for HlsStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HlsStream")
            .field("identity", &self.request().identity)
            .field("can_refresh", &self.lookup.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use allmedia_net::NetConfig;
    use allmedia_stream::Url;

    use super::*;

    fn request(link: &str) -> StreamRequest {
        StreamRequest::new(Url::parse(link).expect("a url")).header("Cookie", "session=abc")
    }

    #[tokio::test]
    async fn a_fresh_link_keeps_the_identity() {
        let net = Net::new(&NetConfig::default()).expect("a client");
        let old = request("https://cdn.example/a.m3u8?sig=1").identity("job 1");
        let stream = HlsStream::new(net.clone(), old.clone())
            .refresh_with(|| Box::pin(async { Ok(request("https://cdn.example/a.m3u8?sig=2")) }));
        stream.refresh().await.expect("a fresh link");
        let now = stream.request();
        assert_eq!(now.url.query(), Some("sig=2"));
        assert_eq!(now.identity.as_deref(), Some("job 1"));

        // Without a way to look it up, the old link stays.
        let stream = HlsStream::new(net, old.clone());
        assert!(
            stream
                .refresh()
                .await
                .is_err_and(|error| error.is_expired())
        );
        assert_eq!(stream.request(), old);
    }

    #[test]
    fn the_debug_form_shows_no_secret() {
        let net = Net::new(&NetConfig::default()).expect("a client");
        let stream = HlsStream::new(net, request("https://cdn.example/a.m3u8?sig=s3cr3t"));
        let printed = format!("{stream:?}");
        assert!(
            !printed.contains("s3cr3t") && !printed.contains("abc"),
            "{printed}"
        );
    }
}
