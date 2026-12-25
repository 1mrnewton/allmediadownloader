//! The message in the corner after an action failed.

use gpui::{BoxShadow, Context, Div, SharedString, div, point, prelude::*, px};

use super::MainView;
use crate::{
    theme::{
        BORDER, CONTROL_SM, R_LG, SHADOW_MENU, SP_8, SP_12, SP_16, STATUS_BAR_H, TEXT_MD, TOAST_W,
        TextExt, Theme,
    },
    ui,
};

/// An error from the last action, shown in the corner for a few seconds.
pub(super) struct Toast {
    pub(super) text: SharedString,
    pub(super) id: u64,
}

impl MainView {
    /// A raised surface above the status bar: the border and the one soft
    /// shadow of its level.
    pub(super) fn render_toast(&self, t: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let toast = self.toast.as_ref()?;
        let (drop, spread) = SHADOW_MENU;
        Some(
            div()
                .absolute()
                .right(px(SP_16))
                .bottom(px(STATUS_BAR_H + SP_16))
                .w(px(TOAST_W))
                .flex()
                .items_start()
                .gap(px(SP_8))
                .p(px(SP_12))
                .rounded(px(R_LG))
                .bg(t.bg_raised)
                .border(px(BORDER))
                .border_color(t.border_raised)
                .shadow(vec![BoxShadow {
                    color: t.shadow_menu,
                    offset: point(px(0.), px(drop)),
                    blur_radius: px(spread),
                    spread_radius: px(0.),
                }])
                // The glyph and the button stand on the text's first line.
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(TEXT_MD.line))
                        .child(ui::icon("failed", t.state_failed)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text(TEXT_MD)
                        .text_color(t.text_primary)
                        .child(toast.text.clone()),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(TEXT_MD.line))
                        .child(
                            ui::icon_button("dismiss", "close", CONTROL_SM, true, t).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.toast = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        )
    }
}
