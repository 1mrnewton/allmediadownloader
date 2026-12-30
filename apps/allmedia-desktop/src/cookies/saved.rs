//! The cookies the core has, by site, as every window shows them. The core
//! sends no event when they change, so all changes go through here.

use allmedia_core::{CookieSite, CookiesFile, CookiesFrom, CoreHandle};
use gpui::{App, Context, EventEmitter, SharedString, Task, WeakEntity};
use tracing::warn;

use super::{importer::Importer, words};

/// The cookies of a site were imported. This is its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Imported(pub(crate) String);

pub(crate) struct Cookies {
    core: CoreHandle,
    /// `None` until the core has said which there are.
    sites: Option<Vec<CookieSite>>,
    /// Those that are being removed. The core may still name them.
    going: Vec<String>,
    reading: Option<Task<()>>,
    /// Those of all windows, open or not any more.
    importers: Vec<WeakEntity<Importer>>,
}

impl EventEmitter<Imported> for Cookies {}

impl Cookies {
    pub(crate) fn new(core: CoreHandle, cx: &mut Context<Self>) -> Self {
        let mut cookies = Self {
            core,
            sites: None,
            going: Vec::new(),
            reading: None,
            importers: Vec::new(),
        };
        cookies.read(cx);
        cookies
    }

    /// By name. `None` while nobody knows.
    pub(crate) fn sites(&self) -> Option<&[CookieSite]> {
        self.sites.as_deref()
    }

    #[cfg(test)]
    pub(super) fn core(&self) -> CoreHandle {
        self.core.clone()
    }

    pub(super) fn has(&self, site: &str) -> bool {
        let mut sites = self.sites.iter().flatten();
        sites.any(|saved| saved.site == site)
    }

    pub(super) fn add_importer(&mut self, importer: WeakEntity<Importer>) {
        self.importers.retain(|one| one.upgrade().is_some());
        self.importers.push(importer);
    }

    /// Whether the user is asked in a window other than that of `asking`.
    pub(super) fn is_busy_elsewhere(&self, asking: &WeakEntity<Importer>, cx: &App) -> bool {
        let mut others = self.importers.iter().filter(|one| *one != asking);
        others.any(|one| one.upgrade().is_some_and(|one| one.read(cx).is_busy()))
    }

    /// Asks the core, which also knows what has expired since. An answer to an
    /// earlier question counts no more.
    pub(crate) fn read(&mut self, cx: &mut Context<Self>) {
        let core = self.core.clone();
        self.reading = Some(cx.spawn(async move |this, cx| {
            let read = core.cookie_sites().await;
            let _ = this.update(cx, |this, cx| match read {
                Ok(mut sites) => {
                    sites.retain(|site| !this.going.contains(&site.site));
                    if this.sites.as_ref() != Some(&sites) {
                        this.sites = Some(sites);
                        cx.notify();
                    }
                }
                // It is closing, and the window with it.
                Err(e) => warn!("the list of saved cookies can't be had: {e}"),
            });
        }));
    }

    /// Looks into what was picked or sent, and keeps nothing of it. The core
    /// reads on a thread of its own.
    pub(super) fn look_into(
        &self,
        from: CookiesFrom,
        cx: &App,
    ) -> Task<Result<CookiesFile, SharedString>> {
        let core = self.core.clone();
        cx.spawn(async move |_| {
            core.read_cookies(from).await.map_err(|e| {
                // The error has no word of what was read.
                warn!("cookies can't be imported: {e}");
                words::file_problem(&e).into()
            })
        })
    }

    /// Takes the cookies of one site. It goes on when the window that asked
    /// for it closes, and only that one hears that it has `failed`.
    pub(super) fn import(
        &mut self,
        from: CookiesFrom,
        site: String,
        failed: impl FnOnce(SharedString, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let imported = core.import_cookies(from, site.as_str()).await;
            let _ = this.update(cx, |this, cx| match imported {
                Ok(site) => this.note_imported(site, cx),
                Err(e) => {
                    warn!("cookies were not imported: {e}");
                    failed(words::not_imported(&site).into(), cx);
                }
            });
        })
        .detach();
    }

    fn note_imported(&mut self, site: CookieSite, cx: &mut Context<Self>) {
        let name = site.site.clone();
        // It is there again, whatever is on its way.
        self.going.retain(|going| *going != name);
        let sites = self.sites.get_or_insert_default();
        match sites.binary_search_by(|saved| saved.site.cmp(&name)) {
            Ok(at) => sites[at] = site,
            Err(at) => sites.insert(at, site),
        }
        cx.emit(Imported(name));
        cx.notify();
        self.read(cx);
    }

    /// Forgets the cookies of a site. It leaves the list at once, and is back
    /// when that has `failed`.
    pub(crate) fn remove(
        &mut self,
        site: String,
        failed: impl FnOnce(SharedString, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        if let Some(sites) = &mut self.sites {
            sites.retain(|saved| saved.site != site);
        }
        self.going.push(site.clone());
        // What it would say may be from before.
        self.reading = None;
        cx.notify();
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let removed = core.remove_cookies(site.as_str()).await;
            let _ = this.update(cx, |this, cx| {
                this.going.retain(|going| *going != site);
                if let Err(e) = removed {
                    warn!("cookies were not removed: {e}");
                    failed(words::not_removed(&site).into(), cx);
                }
                this.read(cx);
            });
        })
        .detach();
    }
}
