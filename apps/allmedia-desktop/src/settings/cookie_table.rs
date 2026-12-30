//! The table of saved cookies (§5.13, Browser), site by site. What they are
//! and how more of them come is in `cookies`.

use allmedia_core::CookieSite;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, FocusHandle, IntoElement, SharedString,
    Subscription, Window, div, prelude::*, px,
};

use super::{
    parts::{column_gap, note},
    values::Row,
    view::SettingsView,
};
use crate::{
    cookies::{
        Cookies, Importer, NotImported,
        words::{self, Place},
    },
    format::{self, Day},
    theme::{
        COOKIE_COL_ADDED, COOKIE_COL_FROM, COOKIE_COL_REMOVE, FeaturesExt, PRESET_ROW_H,
        SETTINGS_HELP_W, SP_4, SP_8, SP_12, TABLE_HEADER_H, TEXT_MD, TEXT_MD_STRONG, TEXT_SM,
        TextExt, Theme, features_data, features_name,
    },
    ui::{Button, ButtonKind, ButtonSize, cut_text},
};

pub(super) struct CookieTable {
    saved: Entity<Cookies>,
    importer: Entity<Importer>,
    /// The "Remove" of each row, by its place, and the button under them.
    remove: Vec<FocusHandle>,
    import: FocusHandle,
    _events: [Subscription; 3],
}

impl CookieTable {
    pub(super) fn new(
        saved: Entity<Cookies>,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> Self {
        let importer = cx.new(|cx| Importer::new(saved.clone(), Place::Settings, cx));
        // Some may have expired since the app started.
        saved.update(cx, Cookies::read);
        let events = [
            cx.observe(&saved, |_, _, cx| cx.notify()),
            // Its dialog comes and goes.
            cx.observe(&importer, |_, _, cx| cx.notify()),
            cx.subscribe_in(&importer, window, |view, _, NotImported(why), _, cx| {
                view.set_refusal(Row::Cookies, why.clone(), cx);
            }),
        ];
        Self {
            saved,
            importer,
            remove: Vec::new(),
            import: cx.focus_handle(),
            _events: events,
        }
    }

    pub(super) fn dialog(&self, cx: &App) -> Option<AnyElement> {
        let dialog = self.importer.read(cx).dialog()?;
        Some(dialog.into_any_element())
    }

    pub(super) fn is_picking(&self, cx: &App) -> bool {
        self.importer.read(cx).is_working()
    }
}

/// What a row of the table says: the site, where its cookies are from and
/// when they came. The first can be out of a file of somebody else.
fn line(site: &CookieSite, today: Option<Day>) -> [String; 3] {
    let added = today.and_then(|today| format::when(site.added_at, today));
    [
        words::shown(&site.site),
        words::source(site.source).to_owned(),
        added.unwrap_or_default(),
    ]
}

impl SettingsView {
    fn import_cookies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_picking || self.over.is_some() {
            return;
        }
        self.clear_refusal(Row::Cookies, cx);
        let pick_path = self.pick_path.clone();
        if let Some(table) = &self.cookies {
            table.importer.update(cx, |importer, cx| {
                importer.pick_file(None, &pick_path, window, cx);
            });
        }
    }

    /// The row goes at once. It is back, with a sentence, if that can't be.
    fn remove_cookies(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_refusal(Row::Cookies, cx);
        let Some(table) = &self.cookies else {
            return;
        };
        let sites = table.saved.read(cx).sites().unwrap_or_default();
        let Some(site) = sites.get(ix).map(|site| site.site.clone()) else {
            return;
        };
        let left = sites.len() - 1;
        let view = cx.weak_entity();
        let failed = move |why: SharedString, cx: &mut App| {
            // The window may be gone by now.
            let _ = view.update(cx, |view, cx| view.set_refusal(Row::Cookies, why, cx));
        };
        table
            .saved
            .update(cx, |saved, cx| saved.remove(site, failed, cx));
        // The button that was pressed belongs to the next row now, or is gone.
        let next = left.checked_sub(1).map(|last| ix.min(last));
        let next = next.and_then(|ix| table.remove.get(ix));
        window.focus(next.unwrap_or(&table.import));
    }

    // ---- drawing ----------------------------------------------------------------

    pub(super) fn cookie_table(
        &mut self,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(table) = &mut self.cookies else {
            return div();
        };
        // `None` until the core has said which there are: it is not yet the
        // time to say that there are none.
        let sites = table.saved.read(cx).sites().map(<[_]>::to_vec);
        let count = sites.as_ref().map_or(0, Vec::len);
        while table.remove.len() < count {
            table.remove.push(cx.focus_handle());
        }
        let (remove, import) = (table.remove.clone(), table.import.clone());
        let gap = column_gap(window);
        let today = Day::today();
        let mut lines = Vec::new();
        if sites.as_ref().is_some_and(Vec::is_empty) {
            lines.push(
                div()
                    .debug_selector(|| "no cookies".into())
                    .text(TEXT_MD)
                    .text_color(t.text_tertiary)
                    .child(words::NONE)
                    .into_any_element(),
            );
        } else if count > 0 {
            lines.push(header(gap, t).into_any_element());
        }
        for (ix, site) in sites.iter().flatten().enumerate() {
            let button = Button::new(("remove cookies", ix), "Remove")
                .kind(ButtonKind::Quiet)
                .size(ButtonSize::Small)
                .focus_handle(&remove[ix])
                .on_press(cx.listener(move |view, click: &ClickEvent, window, cx| {
                    // The second half of a double click would meet the next
                    // row, which has moved up.
                    if click.click_count() < 2 {
                        view.remove_cookies(ix, window, cx);
                    }
                }));
            let row = row(line(site, today), site.all_expired, gap, t).child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(px(COOKIE_COL_REMOVE))
                    .child(
                        div()
                            .debug_selector(move || format!("remove cookies {ix}"))
                            .child(button),
                    ),
            );
            let row = self.reveal.part((Row::Cookies, ix), row, window, cx);
            lines.push(row.into_any_element());
        }
        let refusal = self.refusal(Row::Cookies);
        let import = Button::new("import cookies", words::IMPORT_FILE)
            .focus_handle(&import)
            .on_press(cx.listener(|view, _, window, cx| view.import_cookies(window, cx)));
        let import = div()
            .debug_selector(|| "import cookies".into())
            .child(import);
        let import = div().flex().child(import);
        let import = (self.reveal).part((Row::Cookies, usize::MAX), import, window, cx);
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(px(SP_4))
                    .text(TEXT_MD_STRONG)
                    .text_color(t.text_primary)
                    .child("Cookies"),
            )
            .children(lines)
            .child(import.mt(px(SP_12)))
            .children(refusal.map(|text| note(text, t.state_failed)))
            .child(
                div()
                    .mt(px(SP_12))
                    .max_w(px(SETTINGS_HELP_W))
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .child(words::HELP),
            )
    }

    #[cfg(test)]
    pub(crate) fn saved_sites<'a>(&self, cx: &'a App) -> Option<&'a [CookieSite]> {
        self.cookies.as_ref()?.saved.read(cx).sites()
    }

    /// The rows as they are read.
    #[cfg(test)]
    pub(crate) fn cookie_lines(&self, cx: &App) -> Vec<[String; 3]> {
        let sites = self.saved_sites(cx).unwrap_or_default().iter();
        sites.map(|site| line(site, Day::today())).collect()
    }

    #[cfg(test)]
    pub(crate) fn importer(&self) -> Option<Entity<Importer>> {
        self.cookies.as_ref().map(|table| table.importer.clone())
    }

    /// The control of the table that has the focus: a row's button, or the
    /// one under them.
    #[cfg(test)]
    pub(crate) fn cookie_focus(&self, window: &Window) -> Option<usize> {
        let table = self.cookies.as_ref()?;
        let row = table.remove.iter().position(|it| it.is_focused(window));
        row.or_else(|| table.import.is_focused(window).then_some(usize::MAX))
    }
}

fn header(gap: f32, t: &Theme) -> Div {
    columns(gap, "Site", "From", "Added")
        .child(div().flex_none().w(px(COOKIE_COL_REMOVE)))
        .h(px(TABLE_HEADER_H))
        .text(TEXT_SM)
        .text_color(t.text_tertiary)
}

fn row([site, from, added]: [String; 3], has_expired: bool, gap: f32, t: &Theme) -> Div {
    let site = div()
        .flex()
        .items_center()
        .gap(px(SP_8))
        .child(
            cut_text("site", site, 1)
                .features(features_name())
                .text_color(t.text_primary),
        )
        // They are not sent any more, and the site has to be imported again.
        .children(has_expired.then(|| {
            div()
                .debug_selector(|| "expired".into())
                .flex_none()
                .text(TEXT_SM)
                .text_color(t.state_warning)
                .child("Expired")
        }));
    columns(gap, site, from, added)
        .h(px(PRESET_ROW_H))
        .text(TEXT_MD)
        .features(features_data())
        .text_color(t.text_secondary)
}

/// The columns of the table, for its header and its rows. The buttons come
/// after them. The site has what the others leave.
fn columns(
    gap: f32,
    site: impl IntoElement,
    from: impl IntoElement,
    added: impl IntoElement,
) -> Div {
    let column = |width: f32| div().flex_none().w(px(width));
    div()
        .flex()
        .items_center()
        .gap(px(gap))
        .child(div().flex_1().min_w_0().child(site))
        .child(column(COOKIE_COL_FROM).child(from))
        .child(column(COOKIE_COL_ADDED).child(added))
}
