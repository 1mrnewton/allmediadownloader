//! The toolbar: the link field, the Download button and pause all or
//! resume all.

use gpui::{App, Context, Div, Focusable, Stateful, Window, div, prelude::*, px};

use super::{MainView, model};
use crate::{
    theme::{
        self, BORDER, CONTROL_LG, CONTROL_MD, CONTROL_SM, FeaturesExt, R_MD, SIDEBAR_W, SP_4, SP_6,
        SP_8, SP_12, SP_16, TEXT_SM, TOOLBAR_H, TextExt, Theme,
    },
    ui,
};

impl MainView {
    pub(super) fn render_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = Theme::of(cx);
        let has_link = !self.input.read(cx).text().trim().is_empty();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(SP_8))
            .h(px(TOOLBAR_H))
            .px(px(SP_16))
            .bg(t.bg_chrome)
            .border_b(px(BORDER))
            .border_color(t.border_hairline)
            .child(self.render_link_field(window, &t, cx))
            .child(
                ui::primary_button("download", "Download", has_link, &t).when(has_link, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| this.add(cx)))
                }),
            )
            .child(self.render_pause_all(&t, cx))
    }

    fn render_link_field(
        &self,
        window: &Window,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let focus = self.input.focus_handle(cx);
        // A window behind another shows no focus: the field is at rest
        // there, whatever it will have again when the window comes back.
        let focused = focus.is_focused(window) && window.is_window_active();
        let text = self.input.read(cx).text();
        let (filled, is_link) = (!text.is_empty(), model::looks_like_link(text));
        let refused = self.is_not_a_link(cx);
        let strong = t.border_strong;
        div()
            .id("link-field")
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(SP_8))
            .h(px(CONTROL_LG))
            .pl(px(SP_12))
            // The clear button sits 4 px inside the field's edge.
            .pr(px(if filled { SP_4 } else { SP_12 }))
            .rounded(px(R_MD))
            .bg(t.bg_field)
            .border(px(BORDER))
            .map(|field| {
                // Refused text keeps its edge whether or not the field has
                // focus: it has it at the moment the link is refused.
                if refused {
                    field.border_color(t.state_failed)
                } else if focused {
                    field.border_color(t.focus_ring)
                } else {
                    field
                        .border_color(t.border_control)
                        .hover(move |s| s.border_color(strong))
                }
            })
            .on_click({
                let focus = focus.clone();
                move |_, window, _| window.focus(&focus)
            })
            .child(ui::icon(
                "link",
                if focused {
                    t.text_secondary
                } else {
                    t.text_tertiary
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // A link is a machine string: the zero is slashed.
                    .when(is_link, |text| text.features(theme::features_data()))
                    .child(self.input.clone()),
            )
            .when(filled, |field| {
                field.child(
                    ui::icon_button("clear-link", "close", CONTROL_SM, true, t).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.input.update(cx, |input, cx| input.clear(cx));
                            window.focus(&focus);
                            cx.stop_propagation();
                        }),
                    ),
                )
            })
    }

    /// Whether the field still holds the text the core refused as a link.
    fn is_not_a_link(&self, cx: &App) -> bool {
        self.not_a_link
            .as_deref()
            .is_some_and(|was| was == self.input.read(cx).text())
    }

    /// The message under the link field while it holds text that is not a
    /// link: 4 px under the field, left edges in line, over the list. A
    /// raised surface with the border of its level; like the message in the
    /// corner it has no shadow yet.
    pub(super) fn render_link_message(&self, t: &Theme, cx: &App) -> Option<Div> {
        if !self.is_not_a_link(cx) {
            return None;
        }
        Some(
            div()
                .absolute()
                .left(px(SIDEBAR_W + SP_16))
                .top(px((TOOLBAR_H - CONTROL_LG) / 2. + CONTROL_LG + SP_4))
                .flex()
                .items_center()
                .gap(px(SP_6))
                .px(px(SP_8))
                .py(px(SP_6))
                .rounded(px(R_MD))
                .bg(t.bg_raised)
                .border(px(BORDER))
                .border_color(t.border_raised)
                .child(ui::mark("mark-failed", t.state_failed))
                .child(
                    div()
                        .text(TEXT_SM)
                        .text_color(t.text_primary)
                        .child(model::NOT_A_LINK),
                ),
        )
    }

    /// One button: pause all while anything can be paused, resume all
    /// otherwise. It is disabled when neither would do anything.
    fn render_pause_all(&self, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        if self.list.any_can_pause() {
            ui::icon_button("pause-all", "pause", CONTROL_MD, true, t).on_click(
                cx.listener(|this, _, _, cx| this.run(cx, async |core| core.pause_all().await)),
            )
        } else if self.list.any_can_resume() {
            ui::icon_button("resume-all", "play", CONTROL_MD, true, t).on_click(
                cx.listener(|this, _, _, cx| this.run(cx, async |core| core.resume_all().await)),
            )
        } else {
            ui::icon_button("resume-all", "play", CONTROL_MD, false, t)
        }
    }
}
