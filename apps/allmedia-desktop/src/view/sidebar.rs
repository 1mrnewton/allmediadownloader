//! The sidebar: the filters and, at its foot, the speed meter.

use gpui::{Context, Div, KeyDownEvent, Stateful, Window, div, prelude::*, px};

use super::{
    MainView,
    keys::{TabPlace, TabPlaceExt},
    model::{Counts, Filter},
};
use crate::{
    format,
    theme::{
        self, BORDER, GROUP_LABEL_H, KeyboardNav, NAV_ITEM_H, NAV_MARKER, R_BAR, R_MD, Ring,
        SIDEBAR_TOP, SIDEBAR_TOP_MAC, SIDEBAR_W, SP_8, SP_16, TEXT_MD, TEXT_MD_STRONG, TEXT_SM,
        TEXT_SM_STRONG, TextExt, Theme,
    },
    ui,
};

/// The hover group of a filter, so its label can follow the hover.
const NAV_ITEM: &str = "nav-item";

impl MainView {
    pub(super) fn render_sidebar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = Theme::of(cx);
        let counts = self.list.counts();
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
            .child(group_label("Downloads", &t))
            .child(self.render_nav(counts, window, &t, cx))
            .child(div().flex_1())
            .child(self.render_meter(&t))
    }

    /// The filters: one stop of Tab, and the arrows move inside it.
    fn render_nav(
        &self,
        counts: Counts,
        window: &Window,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let in_front = window.is_window_active();
        let has_ring =
            in_front && cx.global::<KeyboardNav>().0 && self.nav_focus.is_focused(window);
        let focus = self.nav_focus.clone().tab_stop(true);
        div()
            .flex()
            .flex_none()
            .flex_col()
            .tab_place(TabPlace::Nav)
            .track_focus(&focus.tab_index(TabPlace::Nav.index()))
            // The mouse chooses a filter and leaves the keyboard where it is.
            .capture_any_mouse_down(|_, window, _| window.prevent_default())
            .on_key_down(cx.listener(Self::on_nav_key))
            .children(Filter::EVERY.map(|filter| {
                self.render_nav_item(filter, counts, in_front, t, cx)
                    .children((has_ring && self.nav_at == filter).then(|| {
                        theme::focus_ring(Ring::Inside, R_MD, cx)
                            .debug_selector(|| format!("ring {}", filter.label()))
                    }))
            }))
    }

    /// Up and Down move the ring, Return and Space choose the filter it is
    /// on.
    fn on_nav_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "up" => self.nav_at = self.nav_at.beside(false),
            "down" => self.nav_at = self.nav_at.beside(true),
            "enter" | "space" if !event.is_held => self.set_filter(self.nav_at, cx),
            "enter" | "space" => {}
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_nav_item(
        &self,
        filter: Filter,
        counts: Counts,
        in_front: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let count = counts.of(filter);
        let selected = self.filter == filter;
        let (hover, pressed, primary) = (t.fill_hover, t.fill_pressed, t.text_primary);
        // Two counts carry colour: they are the two answers people look for.
        let (count_text, count_color) = match filter {
            Filter::Active => (TEXT_SM_STRONG, t.accent_text),
            Filter::NeedsAttention => (TEXT_SM_STRONG, t.state_failed),
            _ if selected => (TEXT_SM, t.text_secondary),
            _ => (TEXT_SM, t.text_tertiary),
        };
        div()
            .id(filter.label())
            .debug_selector(|| filter.label().to_owned())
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
            .map(|item| {
                if selected {
                    let marker = if in_front { t.accent } else { t.border_strong };
                    item.bg(pressed)
                        .text(TEXT_MD_STRONG)
                        .text_color(primary)
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px((NAV_ITEM_H - NAV_MARKER.1) / 2.))
                                .w(px(NAV_MARKER.0))
                                .h(px(NAV_MARKER.1))
                                .rounded(px(R_BAR))
                                .bg(marker),
                        )
                        .child(ui::icon(filter.icon(), primary))
                } else {
                    item.text(TEXT_MD)
                        .text_color(t.text_secondary)
                        .hover(move |s| s.bg(hover))
                        .active(move |s| s.bg(pressed))
                        .child(ui::icon(filter.icon(), t.text_secondary))
                }
            })
            .child(if selected {
                div().flex_1().child(filter.label())
            } else {
                ui::hover_label(NAV_ITEM, filter.label().into(), |label| {
                    label.text_color(primary)
                })
                .flex_1()
            })
            // Like every count, hidden at zero.
            .when(count > 0, |item| {
                item.child(
                    div()
                        .flex_none()
                        .text(count_text)
                        .text_color(count_color)
                        .child(format::count(count)),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
    }
}

/// The name above a group of filters.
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
