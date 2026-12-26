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
        let key = Key::of(&request.url);
        if let Some(thumb) = self.find(&key) {
            return Ok(Some(thumb));
        }
        let ask = Ask {
            link: Key::of_whole(&request.url),
            page_is_local: request.page_is_local,
        };
        let answer = self.0.join(ask);
        let answer = answer.get_or_init(|| self.0.answer(ask, key, &request));
        answer.await.clone()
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

    async fn answer(&self, ask: Ask, key: Key, request: &ThumbRequest) -> Answer {
        // Whoever asked before may have been done just now.
        if let Some(thumb) = self.folder.find(&key, SystemTime::now()) {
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
                debug!(link = %ask.link, "no reply");
                Some(Error::from(e))
            }
            refused => {
                debug!(link = %ask.link, why = ?refused, "no picture");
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

#[cfg(test)]
mod tests {
    use std::{
        io::Read,
        net::{IpAddr, TcpListener},
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use allmedia_net::NetConfig;
    use allmedia_testkit::{Page, serve_pages_logged};

    use super::*;
    use crate::testing::{PNG, TempFolder};

    fn thumbs(folder: &TempFolder, public_page: Rule) -> Thumbs {
        let net = Net::new(&NetConfig::default()).unwrap();
        let folder = folder.path().to_owned();
        Thumbs::with_rule(net, folder, Limits::default(), public_page).unwrap()
    }

    /// A router that must not hear from us, and how many requests it got.
    fn router(address: &str) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind((address.trim_matches(['[', ']']), 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                if matches!(socket.unwrap().read(&mut [0; 1024]), Ok(1..)) {
                    count.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        (format!("http://{address}:{port}/reboot"), requests)
    }

    /// Asks for `router` directly and through a public server.
    async fn assert_not_sent_to(router: &str, rule: Rule, name: &str) {
        let site = serve_pages_logged(vec![
            Page::new("/a.png", "image/png", PNG),
            Page::redirect("/moved", "/a.png"),
            Page::redirect("/attack", router),
            Page::redirect("/hidden", "/attack"),
        ])
        .await;
        let folder = TempFolder::new(name);
        let thumbs = thumbs(&folder, rule);
        let get = async |link: &str| {
            let url = Url::parse(link).unwrap();
            thumbs.get(ThumbRequest::new(url)).await
        };
        // The rule lets the public server through, also by a redirect.
        for path in ["/a.png", "/moved"] {
            let thumb = get(&format!("{}{path}", site.base)).await.unwrap();
            assert!(thumb.is_some(), "{path}");
        }
        for link in [
            router.to_owned(),
            format!("{}/attack", site.base),
            format!("{}/hidden", site.base),
        ] {
            let answer = get(&link).await;
            assert!(matches!(answer, Ok(None)), "{link}: {answer:?}");
        }
    }

    #[tokio::test]
    async fn a_redirect_to_a_private_address_is_not_followed() {
        // 127.0.0.1 is the internet here, and ::1 the user's network.
        let (link, requests) = router("[::1]");
        let rule = Rule {
            link: |_| true,
            address: |address: IpAddr| address.is_ipv4(),
        };
        assert_not_sent_to(&link, rule, "router-address").await;
        assert_eq!(requests.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_redirect_to_a_private_name_is_not_followed() {
        // As through a proxy, where no address is known.
        let (link, requests) = router("127.0.0.1");
        let rule = Rule {
            link: |url| url.host_str() != Some("localhost"),
            address: |_| true,
        };
        let link = link.replace("127.0.0.1", "localhost");
        assert_not_sent_to(&link, rule, "router-name").await;
        assert_eq!(requests.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_name_with_a_private_address_for_now_is_no_missing_picture() {
        static LOGGED_IN: AtomicBool = AtomicBool::new(false);
        // As in a Wi-Fi that sends everybody to its own page at first.
        let rule = Rule {
            link: |_| true,
            address: |_| LOGGED_IN.load(Ordering::SeqCst),
        };
        let site = serve_pages_logged(vec![Page::new("/a.png", "image/png", PNG)]).await;
        let link = format!("{}/a.png", site.base).replace("127.0.0.1", "localhost");
        let request = ThumbRequest::new(Url::parse(&link).unwrap());
        let folder = TempFolder::new("wifi");
        let limits = Limits {
            failed_for: Duration::ZERO,
            ..Limits::default()
        };
        let net = Net::new(&NetConfig::default()).unwrap();
        let thumbs = Thumbs::with_rule(net, folder.path().to_owned(), limits, rule).unwrap();

        let answer = thumbs.get(request.clone()).await;
        assert!(matches!(answer, Err(Error::Network(_))), "{answer:?}");
        assert_eq!(site.request_log.lock().unwrap().len(), 0);
        LOGGED_IN.store(true, Ordering::SeqCst);
        assert!(thumbs.get(request).await.unwrap().is_some());
    }

    #[test]
    fn the_rule_for_public_pages() {
        let rule = Rule::PUBLIC_PAGE;
        for (link, address, allowed) in [
            ("https://i.example/a.jpg", "93.184.216.34", true),
            ("http://192.168.1.1/a.jpg", "192.168.1.1", false),
            ("http://router/a.jpg", "10.0.0.1", false),
            ("http://[fe80::1]/a.jpg", "fe80::1", false),
        ] {
            assert_eq!((rule.link)(&Url::parse(link).unwrap()), allowed, "{link}");
            assert_eq!((rule.address)(address.parse().unwrap()), allowed);
        }
    }
}
