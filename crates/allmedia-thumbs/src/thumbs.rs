use std::{
    collections::HashMap,
    fmt, io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant, SystemTime},
};

use allmedia_net::{Net, Url};
use tokio::{sync::OnceCell, task::spawn_blocking};
use tracing::debug;

use crate::{
    Error, Limits, Thumb, ThumbRequest,
    fetch::{Refused, Rule, fetch},
    folder::Folder,
    key::Key,
    refusals::{Ask, Refusal, Refusals},
    slots::Slots,
};

/// Turns links of pictures into files. Cheap to clone; clones share the
/// folder, the limits and what is being fetched.
///
/// A folder belongs to one `Thumbs` and its clones at a time.
#[derive(Clone)]
pub struct Thumbs(Arc<Shared>);

struct Shared {
    net: Net,
    limits: Limits,
    folder: Arc<Folder>,
    slots: Slots,
    refusals: Mutex<Refusals>,
    /// What is being fetched. Those who wait for it keep it alive.
    running: Mutex<HashMap<Ask, Weak<OnceCell<Answer>>>>,
    /// The rule for the pictures of public pages.
    public_page: Rule,
}

type Answer = Result<Option<Thumb>, Error>;

impl fmt::Debug for Thumbs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Thumbs")
            .field("limits", &self.0.limits)
            .finish_non_exhaustive()
    }
}

impl Thumbs {
    /// Opens `folder`, which is made if it does not exist, and removes what a
    /// crash left there of a picture. Reads the list of the files, not the
    /// files, and waits for the disk while it does.
    pub fn new(net: Net, folder: impl Into<PathBuf>, limits: Limits) -> Result<Self, Error> {
        Self::with_rule(net, folder.into(), limits, Rule::PUBLIC_PAGE)
    }

    /// With another rule for public pages, because the servers of the tests
    /// are all on this machine.
    pub(crate) fn with_rule(
        net: Net,
        folder: PathBuf,
        limits: Limits,
        public_page: Rule,
    ) -> Result<Self, Error> {
        let folder = Folder::open(
            folder,
            limits.folder_bytes,
            limits.folder_files,
            SystemTime::now(),
        )?;
        Ok(Self(Arc::new(Shared {
            net,
            slots: Slots::new(limits.at_once, limits.per_host),
            limits,
            folder: Arc::new(folder),
            refusals: Mutex::default(),
            running: Mutex::default(),
            public_page,
        })))
    }

    /// The picture behind a link: from the folder, or else from its server.
    ///
    /// `None` means that there is no picture that can be used, and that the
    /// server is not asked again for some time, however often this is called
    /// ([`Limits::gone_for`]). An [`Error`] means that it is not known.
    ///
    /// Calls for the same link share one request, whatever headers they give.
    /// If one of them is dropped, another goes on.
    pub async fn get(&self, request: ThumbRequest) -> Result<Option<Thumb>, Error> {
        let ask = Ask {
            key: Key::of(&request.url),
            page_is_local: request.page_is_local,
        };
        if let Some(thumb) = self.find(&ask.key) {
            return Ok(Some(thumb));
        }
        let answer = self.0.join(ask);
        let answer = answer.get_or_init(|| self.0.answer(ask, &request)).await;
        answer.clone()
    }

    /// The picture behind a link if it is in the folder. Asks no server.
    ///
    /// Looks once at the disk, so it can be called for a whole list at the
    /// start of the app.
    pub fn cached(&self, url: &Url) -> Option<Thumb> {
        self.find(&Key::of(url))
    }

    /// Reads the folder again and removes the pictures not used for longest
    /// until it is within the limits. [`Thumbs::get`] keeps to them by itself;
    /// this is for a folder that somebody else has changed.
    pub async fn trim(&self) -> Result<(), Error> {
        let folder = self.0.folder.clone();
        on_disk(move || folder.trim(SystemTime::now())).await
    }

    /// Removes all pictures and forgets which links led to none. One that is
    /// being fetched meanwhile can still arrive.
    pub async fn clear(&self) -> Result<(), Error> {
        lock(&self.0.refusals).clear();
        let folder = self.0.folder.clone();
        on_disk(move || folder.clear()).await
    }

    fn find(&self, key: &Key) -> Option<Thumb> {
        self.0.folder.find(key, SystemTime::now())
    }
}

impl Shared {
    /// The place for the answer to `ask`, one for all who wait for it.
    fn join(&self, ask: Ask) -> Arc<OnceCell<Answer>> {
        let mut running = lock(&self.running);
        if let Some(answer) = running.get(&ask).and_then(Weak::upgrade) {
            return answer;
        }
        running.retain(|_, answer| answer.strong_count() > 0);
        let answer = Arc::new(OnceCell::new());
        running.insert(ask, Arc::downgrade(&answer));
        answer
    }

    async fn answer(&self, ask: Ask, request: &ThumbRequest) -> Answer {
        // Whoever asked before may have been done just now.
        if let Some(thumb) = self.folder.find(&ask.key, SystemTime::now()) {
            return Ok(Some(thumb));
        }
        let known = lock(&self.refusals).get(&ask, Instant::now());
        if let Some(refusal) = known {
            return refusal.map_or(Ok(None), Err);
        }

        let rule = if ask.page_is_local {
            Rule::LOCAL_PAGE
        } else {
            self.public_page
        };
        let (header, picture) =
            match fetch(&self.net, request, rule, &self.slots, &self.limits).await {
                Ok(fetched) => fetched,
                Err(refused) => return self.refuse(ask, refused),
            };

        let folder = self.folder.clone();
        let key = ask.key;
        let kept = on_disk(move || folder.put(key, &header, &picture, SystemTime::now())).await;
        if let Err(e) = &kept {
            debug!(picture = %key, error = %e, "a picture was not kept");
            self.remember(ask, Some(e.clone()), self.limits.failed_for);
        }
        kept.map(Some)
    }

    /// Remembers that there is no picture, and says so.
    fn refuse(&self, ask: Ask, refused: Refused) -> Answer {
        let wait = refused.wait(&self.limits);
        let refusal = match refused {
            // Its text names the link, and logs end up on the disk.
            Refused::Network(e) => {
                debug!(picture = %ask.key, "no reply");
                Some(Error::from(e))
            }
            refused => {
                debug!(picture = %ask.key, why = ?refused, "no picture");
                None
            }
        };
        self.remember(ask, refusal.clone(), wait);
        refusal.map_or(Ok(None), Err)
    }

    fn remember(&self, ask: Ask, refusal: Refusal, wait: Duration) {
        lock(&self.refusals).add(ask, refusal, wait, Instant::now());
    }
}

/// Runs `work` where it may wait for the disk. It is finished also if nobody
/// waits for it any more.
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, Error> {
    match spawn_blocking(work).await {
        Ok(result) => result.map_err(Error::from),
        Err(e) => Err(io::Error::other(e).into()),
    }
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}
