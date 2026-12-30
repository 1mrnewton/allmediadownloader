//! The toolbar: the link field, the Download button, pause all or resume
//! all, and the settings.

use gpui::{
    App, ClickEvent, Context, Div, Focusable, SharedString, Stateful, Window, div, prelude::*, px,
};

use super::{
    MainView,
    keys::{TabPlace, TabPlaceExt},
    model,
    words::key,
};
use crate::{
    settings_window,
    theme::{
        self, BORDER, BUTTON_PRIMARY_MIN_W, CONTROL_LG, FeaturesExt, R_MD, Ring, SIDEBAR_W, SP_4,
        SP_6, SP_8, SP_12, SP_16, TEXT_SM, TOOLBAR_H, TextExt, Theme,
    },
    ui::{self, Button, ButtonKind, ButtonSize, IconButton},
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
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(SP_8))
                    .tab_place(TabPlace::Toolbar)
                    // A press leaves the focus in the field, for the next
                    // link.
                    .capture_any_mouse_down(|_, window, _| window.prevent_default())
                    .child(
                        Button::new("download", "Download")
                            .kind(ButtonKind::Primary)
                            .size(ButtonSize::Large)
                            .min_width(BUTTON_PRIMARY_MIN_W)
                            .disabled(!has_link)
                            .on_press(cx.listener(|this, click: &ClickEvent, window, cx| {
                                this.add(cx);
                                // The button goes out with the text.
                                if click.is_keyboard() {
                                    this.focus_link(window, cx);
                                }
                            })),
                    )
                    .child(self.render_pause_all(cx))
                    .child(
                        IconButton::new("settings", "settings", "Settings")
                            .shortcut(key::SETTINGS)
                            .on_press(|_, _, cx| settings_window::open(None, cx)),
                    ),
            )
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
        let refused = self.refusal(cx).is_some();
        let strong = t.border_strong;
        self.link_field_actions(div().id("link-field"), cx)
            .debug_selector(|| "link field".to_owned())
            .relative()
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
                    // Escape does the same, so Tab passes it.
                    IconButton::new("clear-link", "close", "Clear")
                        .shortcut(key::CLEAR)
                        .small()
                        .tab_stop(false)
                        .on_press(cx.listener(move |this, _, window, cx| {
                            this.input.update(cx, |input, cx| input.clear(cx));
                            window.focus(&this.input.focus_handle(cx));
                            cx.stop_propagation();
                        })),
                )
            })
            // A field shows its focus whichever way it came.
            .when(focused, |field| {
                field.child(theme::focus_ring(Ring::Flush, R_MD, cx).m(px(-BORDER)))
            })
    }

    /// What is wrong with the text in the field, while it holds what the core
    /// refused.
    fn refusal(&self, cx: &App) -> Option<SharedString> {
        let refused = self.not_a_link.as_ref()?;
        (refused.text == self.input.read(cx).text()).then(|| refused.why.clone())
    }

    /// The message under the link field while it holds text that can't be
    /// downloaded: 4 px under the field, left edges in line, over the list.
    /// In a small window it takes a second line.
    pub(super) fn render_link_message(&self, t: &Theme, cx: &App) -> Option<Div> {
        let message = self.refusal(cx)?;
        let mark = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(TEXT_SM.line))
            .child(ui::mark("mark-failed", t.state_failed));
        let text = div()
            .min_w_0()
            .text(TEXT_SM)
            .text_color(t.text_primary)
            .child(message);
        let message = ui::floating(R_MD, t)
            .debug_selector(|| "link message".to_owned())
            .min_w_0()
            .flex()
            .gap(px(SP_6))
            .px(px(SP_8))
            .py(px(SP_6))
            .child(mark)
            .child(text);
        Some(
            div()
                .absolute()
                .left(px(SIDEBAR_W + SP_16))
                .right(px(SP_16))
                .top(px((TOOLBAR_H - CONTROL_LG) / 2. + CONTROL_LG + SP_4))
                .flex()
                .child(message),
        )
    }

    /// One button: pause all while anything can be paused, resume all
    /// otherwise. It is disabled when neither would do anything.
    fn render_pause_all(&self, cx: &mut Context<Self>) -> IconButton {
        let button = if self.list.any_can_pause() {
            IconButton::new("pause-all", "pause", "Pause all")
        } else {
            IconButton::new("pause-all", "play", "Resume all").disabled(!self.list.any_can_resume())
        };
        button
            .shortcut(key::PAUSE_ALL)
            .on_press(cx.listener(|this, _, _, cx| this.toggle_all(cx)))
    }
}
