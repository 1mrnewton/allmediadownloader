//! The sidebar: the filters and, at its foot, the speed meter.

use gpui::{Context, Div, Stateful, Window, div, prelude::*, px};

use super::{
    MainView,
    model::{Counts, Filter},
};
use crate::{
    format,
    theme::{
        BORDER, GROUP_LABEL_H, NAV_ITEM_H, NAV_MARKER, OneLine, R_BAR, R_MD, SIDEBAR_TOP,
        SIDEBAR_TOP_MAC, SIDEBAR_W, SP_8, SP_16, TEXT_MD, TEXT_MD_STRONG, TEXT_SM, TEXT_SM_STRONG,
        TextExt, Theme,
    },
    ui,
};

impl MainView {
    pub(super) fn render_sidebar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = Theme::of(cx);
        let counts = self.list.counts();
        let in_front = window.is_window_active();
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
            .children(
                Filter::EVERY.map(|filter| self.render_nav_item(filter, counts, in_front, &t, cx)),
            )
            .child(div().flex_1())
            .child(self.render_speed_card())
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
                        .hover(move |s| s.bg(hover).text_color(primary))
                        .active(move |s| s.bg(pressed).text_color(primary))
                        .child(ui::icon(filter.icon(), t.text_secondary))
                }
            })
            .child(div().flex_1().min_w_0().one_line().child(filter.label()))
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
