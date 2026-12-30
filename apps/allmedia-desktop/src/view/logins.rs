//! Downloads that need the user's login: their rows lead to the import of
//! cookies (`crate::cookies`), and say when there is something new to try
//! them with. Nothing is tried again by itself.

use allmedia_core::JobId;
use allmedia_ipc::Answer;
use gpui::{AppContext, Context, Entity, Subscription, Window};

use super::{
    MainView, failures,
    model::{Downloads, Row, State},
    needs::Surroundings,
};
use crate::cookies::{
    Cookies, Imported, Importer, NotImported, SignIns, Wanted,
    words::{self, Place},
};

/// What the window has of the user's cookies.
pub(super) struct Logins {
    /// The sites there are some of: one list for all windows.
    pub(super) saved: Entity<Cookies>,
    pub(super) importer: Entity<Importer>,
    /// Which downloads can be tried with something new.
    pub(super) seen: SignIns,
    _events: [Subscription; 4],
}

impl Logins {
    pub(super) fn new(saved: Entity<Cookies>, cx: &mut Context<MainView>) -> Self {
        let importer = cx.new(|cx| Importer::new(saved.clone(), Place::Elsewhere, cx));
        let events = [
            cx.observe(&saved, |this, saved, cx| {
                this.logins.follow(&saved, cx);
                cx.notify();
            }),
            // From the settings too: there is no other place for it.
            cx.subscribe(&saved, |this, _, Imported(site), cx| {
                this.logins.seen.imported(site);
                this.say(words::imported(site), cx);
            }),
            cx.observe(&importer, |_, _, cx| cx.notify()),
            cx.subscribe(&importer, |this, _, NotImported(why), cx| {
                this.complain(why.clone(), cx);
            }),
        ];
        let mut logins = Self {
            saved,
            importer,
            seen: SignIns::default(),
            _events: events,
        };
        logins.follow(&logins.saved.clone(), cx);
        logins
    }

    /// Lets go of what belongs to the window, because that goes.
    pub(super) fn leave_window(&mut self, cx: &mut Context<MainView>) {
        let Self {
            importer,
            // The app's, whatever window shows them.
            saved: _,
            seen: _,
            _events: _,
        } = self;
        importer.update(cx, |importer, cx| importer.leave_window(cx));
    }

    fn follow(&mut self, saved: &Entity<Cookies>, cx: &Context<MainView>) {
        self.seen.follow(saved.read(cx).sites().unwrap_or_default());
    }
}

impl Row {
    /// Whether it has failed because nobody was signed in, or not any more.
    pub(super) fn needs_login(&self) -> bool {
        let details = &self.job.details;
        self.state() == State::Failed && failures::needs_login(details.failure, &details.facts)
    }

    /// The same, or it was refused with the saved login.
    pub(super) fn is_about_login(&self) -> bool {
        let details = &self.job.details;
        self.state() == State::Failed && failures::is_about_login(details.failure, &details.facts)
    }

    /// The same, or it may be so: the server only said no.
    fn may_need_login(&self) -> bool {
        let details = &self.job.details;
        self.state() == State::Failed && failures::may_need_login(details.failure, &details.facts)
    }

    /// The site whose cookies could help.
    pub(super) fn wants_cookies_of(&self) -> Wanted {
        let page = self.job.details.page_host.clone();
        Wanted::new(
            self.host().into_iter().chain(page),
            self.job.details.site.clone(),
        )
    }

    /// Whether a login could help and there is one that it was not tried with.
    pub(super) fn has_new_login(&self, around: &Surroundings) -> bool {
        let got_some = self.job.details.facts.cookies_sent;
        self.is_about_login()
            && around
                .logins
                .has_new(self.job.id, &self.wants_cookies_of(), got_some)
    }
}

impl Downloads {
    /// Those of these downloads that cookies could help.
    pub(super) fn may_need_login(&self, ids: &[JobId]) -> Vec<JobId> {
        let rows = self.those(ids, Row::may_need_login);
        rows.into_iter().map(|row| row.job.id).collect()
    }
}

impl MainView {
    /// Has the user pick a `cookies.txt` for the site of these downloads, or
    /// of the first of them that needs one.
    pub(super) fn import_cookies(
        &mut self,
        ids: &[JobId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.list.may_need_login(ids);
        let Some(row) = ids.first().and_then(|id| self.list.get(*id)) else {
            return;
        };
        let wanted = row.wants_cookies_of();
        let pick_path = self.pick_path.clone();
        self.logins.importer.update(cx, |importer, cx| {
            importer.pick_file(Some(wanted), &pick_path, window, cx);
        });
    }

    /// Asks the user about the cookies that the extension handed over for the
    /// page of `site`. The window comes forward with the question, and stays
    /// where it is without one: then the user reads why in the browser, whose
    /// popup would close.
    pub(crate) fn take_cookies(
        &mut self,
        site: String,
        json: Vec<u8>,
        answer: Answer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.asking.is_some()
            || self.crashed.is_some()
            || self.linking.is_some()
            || self.choosing.is_open()
        {
            answer.refuse_with(words::ASKING);
            return;
        }
        let answer = move |opened, window: &mut Window, cx: &mut gpui::App| match opened {
            Ok(()) => {
                cx.activate(true);
                window.activate_window();
                answer.accept();
            }
            Err(why) => {
                answer.refuse_with(why);
            }
        };
        self.logins.importer.update(cx, |importer, cx| {
            importer.hand_over(json, site, answer, window, cx);
        });
    }

    /// Whether the dialog about cookies is open.
    pub(super) fn asks_for_cookies(&self, cx: &gpui::App) -> bool {
        self.logins.importer.read(cx).is_open()
    }
}
