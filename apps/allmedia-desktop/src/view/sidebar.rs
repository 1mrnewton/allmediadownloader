//! The sidebar: the filters and the categories and, at its foot, the speed
//! meter.

use allmedia_core::settings::Category;
use gpui::{
    Context, Div, ElementId, Hsla, KeyDownEvent, SharedString, Stateful, Window, div, prelude::*,
    px,
};

use super::{
    MainView,
    keys::{TabPlace, TabPlaceExt},
    model::{Counts, Filter, NavItem},
};
use crate::{
    settings::glyph_of,
    theme::{
        self, BORDER, FileKind, GROUP_LABEL_H, NAV_ITEM_H, NAV_MARKER, R_BAR, R_MD, Ring,
        SIDEBAR_TOP, SIDEBAR_TOP_MAC, SIDEBAR_W, SP_8, SP_16, TEXT_MD, TEXT_MD_STRONG, TEXT_SM,
        TEXT_SM_STRONG, TextExt, Theme,
    },
    ui::{self, Scrollbar, shows_ring},
};

/// The hover group of an item, so its label can follow the hover.
const NAV_ITEM: &str = "nav-item";

impl MainView {
    pub(super) fn render_sidebar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = Theme::of(cx);
        // On macOS the window's buttons sit in the sidebar's top corner.
        let top = if cfg!(target_os = "macos") {
            SIDEBAR_TOP_MAC
        } else {
            SIDEBAR_TOP
        };
        div()
            .flex_none()
            .w(px(SIDEBAR_W))
            .h_full()
            .flex()
            .flex_col()
            .pt(px(top))
            .bg(t.bg_chrome)
            .border_r(px(BORDER))
            .border_color(t.border_hairline)
            .child(self.render_nav(window, &t, cx))
            .child(self.render_meter(&t))
    }

    /// The items in their groups: one stop of Tab, and the arrows move inside
    /// it. What the window has no room for is scrolled to.
    fn render_nav(&self, window: &Window, t: &Theme, cx: &mut Context<Self>) -> Div {
        let counts = self.list.counts();
        let in_front = window.is_window_active();
        let has_ring = shows_ring(&self.nav_focus, window, cx);
        let focus = self.nav_focus.clone().tab_stop(true);
        let scrollbar = self.nav_scrollbar.clone();
        // One child for each item, which is what `reveal_nav_item` counts. The
        // label of a group is in that of its first one, and comes into view
        // together with it.
        let items = self.list.nav().into_iter().enumerate().map(|(at, item)| {
            let label = match item {
                _ if at == 0 => Some(group_label("Downloads", t)),
                _ if at == Filter::EVERY.len() => Some(group_label("Categories", t).mt(px(SP_16))),
                _ => None,
            };
            let item = self
                .render_nav_item(item, &counts, in_front, t, cx)
                .children((has_ring && self.nav_at == item).then(|| {
                    let name = self.nav_item_name(item);
                    theme::focus_ring(Ring::Inside, R_MD, cx)
                        .debug_selector(move || format!("ring {name}"))
                }));
            div()
                .flex()
                .flex_none()
                .flex_col()
                .children(label)
                .child(item)
        });
        let items: Vec<_> = items.collect();
        div()
            .debug_selector(|| "the nav".into())
            .relative()
            .flex_1()
            .min_h_0()
            .tab_place(TabPlace::Nav)
            .track_focus(&focus.tab_index(TabPlace::Nav.index()))
            // The mouse chooses an item and leaves the keyboard where it is.
            .capture_any_mouse_down(|_, window, _| window.prevent_default())
            .on_key_down(cx.listener(Self::on_nav_key))
            .child(
                div()
                    .id("nav")
                    .size_full()
                    .flex()
                    .flex_col()
                    // The last item stands off the line over the meter.
                    .pb(px(SP_8))
                    .overflow_y_scroll()
                    .track_scroll(&self.nav_scroll)
                    .on_scroll_wheel(move |_, _, cx| scrollbar.update(cx, Scrollbar::show))
                    .children(items),
            )
            .child(self.nav_scrollbar.clone())
    }

    /// Up and Down move the ring through all groups, Return and Space choose
    /// the item it is on.
    fn on_nav_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "up" => self.step_in_nav(false, cx),
            "down" => self.step_in_nav(true, cx),
            "enter" | "space" if !event.is_held => self.set_filter(self.nav_at, cx),
            "enter" | "space" => {}
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The first item and the last are the ends.
    fn step_in_nav(&mut self, down: bool, cx: &mut Context<Self>) {
        let items = self.list.nav();
        let at = items.iter().position(|&item| item == self.nav_at);
        let to = at.map_or(0, |at| if down { at + 1 } else { at.saturating_sub(1) });
        if let Some(&item) = items.get(to) {
            self.nav_at = item;
        }
        self.reveal_nav_item(cx);
    }

    /// Brings the item the keyboard is on into view.
    pub(super) fn reveal_nav_item(&mut self, cx: &mut Context<Self>) {
        let mut items = self.list.nav().into_iter();
        if let Some(at) = items.position(|item| item == self.nav_at) {
            self.nav_scroll.scroll_to_item(at);
            self.nav_scrollbar.update(cx, Scrollbar::show);
            cx.notify();
        }
    }

    /// The categories are those of the settings from now on. What is chosen
    /// stays so in another place and under another name, and All takes over
    /// from a category that is gone.
    pub(super) fn follow_categories(&mut self, cx: &mut Context<Self>) {
        let Some(places) = self.list.set_categories(&self.settings.categories) else {
            return;
        };
        let nav_at = self.nav_at.moved(&places);
        match self.filter.moved(&places) {
            Some(item) => self.filter = item,
            None => self.set_filter(Filter::All, cx),
        }
        self.nav_at = nav_at.unwrap_or(self.filter);
        cx.notify();
    }

    /// What tests call an item. A category can have the name of a filter.
    fn nav_item_name(&self, item: NavItem) -> String {
        let label = self.list.nav_label(item);
        match item {
            NavItem::Filter(_) | NavItem::Torrents => label.to_owned(),
            NavItem::Category(_) | NavItem::Other => format!("category {label}"),
        }
    }

    fn render_nav_item(
        &self,
        item: NavItem,
        counts: &Counts,
        in_front: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let count = counts.of(item);
        let selected = self.filter == item;
        let (hover, pressed, primary) = (t.fill_hover, t.fill_pressed, t.text_primary);
        // Two counts carry colour: they are the two answers people look for.
        let (count_text, count_color) = match item {
            NavItem::Filter(Filter::Active) => (TEXT_SM_STRONG, t.accent_text),
            NavItem::Filter(Filter::NeedsAttention) if counts.failed > 0 => {
                (TEXT_SM_STRONG, t.state_failed)
            }
            NavItem::Filter(Filter::NeedsAttention) => (TEXT_SM_STRONG, t.state_warning),
            _ if selected => (TEXT_SM, t.text_secondary),
            _ => (TEXT_SM, t.text_tertiary),
        };
        let ink = if selected { primary } else { t.text_secondary };
        let (glyph, glyph_color) = glyph(item, self.category_of(item), ink, t);
        let label = SharedString::from(self.list.nav_label(item).to_owned());
        let name = self.nav_item_name(item);
        let counted = format!("{name}: {count}");
        div()
            .id(id_of(item))
            .debug_selector(move || name)
            .group(NAV_ITEM)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(SP_8))
            .h(px(NAV_ITEM_H))
            .mx(px(SP_8))
            .px(px(SP_8))
            .rounded(px(R_MD))
            .text_color(ink)
            .map(|item| {
                if selected {
                    let marker = if in_front { t.accent } else { t.border_strong };
                    item.bg(pressed).text(TEXT_MD_STRONG).child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px((NAV_ITEM_H - NAV_MARKER.1) / 2.))
                            .w(px(NAV_MARKER.0))
                            .h(px(NAV_MARKER.1))
                            .rounded(px(R_BAR))
                            .bg(marker),
                    )
                } else {
                    item.text(TEXT_MD)
                        .hover(move |s| s.bg(hover))
                        .active(move |s| s.bg(pressed))
                }
            })
            .child(ui::icon(glyph, glyph_color))
            .child(one_line(label, (!selected).then_some(primary)))
            .children(
                ui::count(count, count_color)
                    .map(|count| count.text(count_text).debug_selector(move || counted)),
            )
            // The pointer is on it, so it is in sight: nothing moves away under
            // the pointer to show more of its group.
            .on_click(cx.listener(move |this, _, _, cx| this.choose(item, cx)))
    }

    fn category_of(&self, item: NavItem) -> Option<&Category> {
        match item {
            NavItem::Category(at) => self.list.category(at),
            _ => None,
        }
    }
}

fn id_of(item: NavItem) -> ElementId {
    match item {
        NavItem::Filter(filter) => filter.label().into(),
        NavItem::Category(at) => ("category", at).into(),
        NavItem::Other => "other".into(),
        NavItem::Torrents => "torrents".into(),
    }
}

/// The icon of an item and its colour. A filter has that of its label, `ink`;
/// a kind of file keeps its own (§2.4), chosen or not.
fn glyph(item: NavItem, category: Option<&Category>, ink: Hsla, t: &Theme) -> (&'static str, Hsla) {
    match item {
        NavItem::Filter(filter) => (filter.icon(), ink),
        NavItem::Category(_) | NavItem::Other => {
            let kind = category.map_or(FileKind::Other, |one| glyph_of(one.kind));
            (kind.icon(), kind.color(t))
        }
        NavItem::Torrents => ("torrent", t.type_other),
    }
}

/// The label of an item on one line: people name categories as they like. It
/// has the colour `hover` while the pointer is on the item, and the whole name
/// in a tooltip then if it was cut. Both looks are there, as in
/// [`ui::hover_label`].
fn one_line(label: SharedString, hover: Option<Hsla>) -> Div {
    let text = |id| ui::cut_text(id, label.clone(), 1);
    let place = div().relative().flex_1().min_w_0();
    let Some(hover) = hover else {
        return place.child(text("label"));
    };
    place
        .child(
            div()
                .group_hover(NAV_ITEM, |s| s.invisible())
                .child(text("label")),
        )
        .child(
            div()
                .absolute()
                .inset_0()
                .invisible()
                .group_hover(NAV_ITEM, |s| s.visible())
                .text_color(hover)
                .child(text("label under the pointer")),
        )
}

/// The name above a group of items.
fn group_label(label: &'static str, t: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(GROUP_LABEL_H))
        .pl(px(SP_16))
        .text(TEXT_SM_STRONG)
        .text_color(t.text_tertiary)
        .child(label)
}

#[cfg(test)]
mod tests {
    use allmedia_core::settings::standard;

    use super::*;

    #[test]
    fn a_kind_of_file_has_the_glyph_and_the_colour_of_its_rows() {
        for t in [Theme::dark(), Theme::light()] {
            let ink = t.text_secondary;
            let shown = standard().into_iter().map(|one| {
                let (icon, color) = glyph(NavItem::Category(0), Some(&one), ink, &t);
                (one.name, icon, color)
            });
            let wanted = [
                ("Video", "video", t.type_video),
                ("Audio", "audio", t.type_audio),
                ("Images", "image", t.type_image),
                ("Archives", "archive", t.type_archive),
                ("Documents", "document", t.type_document),
                ("Programs", "app", t.type_app),
            ];
            assert!(shown.eq(wanted.map(|(name, icon, color)| (name.to_owned(), icon, color))));
            let plain = |item| glyph(item, None, ink, &t);
            assert_eq!(plain(NavItem::Other), ("file", t.type_other));
            assert_eq!(plain(NavItem::Torrents), ("torrent", t.type_other));
            // Only a filter goes by its label.
            assert_eq!(plain(Filter::Done.into()), ("done", ink));
        }
    }
}
