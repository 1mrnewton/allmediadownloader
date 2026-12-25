//! The licences of what the app is made with (§5.13, About): a long text to
//! read, laid out as the box of a crash report (§5.23).

use gpui::{
    Context, DismissEvent, Entity, EventEmitter, FocusHandle, IntoElement, KeyDownEvent, Render,
    ScrollHandle, SharedString, Window, div, point, prelude::*, px,
};

use super::{
    overlay::Overlay,
    parts::{cycle_focus, shows_ring, tab_direction},
    scrollbar::Scrollbar,
};
use crate::{
    theme::{
        BORDER, BUTTON_MIN_W, FeaturesExt, R_MD, Ring, SHEET_W, SHEET_WINDOW_MARGIN, SP_8, SP_12,
        SP_20, TEXT_LG, TEXT_SM, TextExt, Theme, features_data, focus_ring,
    },
    ui::{Button, ButtonSize},
};

pub(super) struct Licences {
    text: SharedString,
    /// The box with the text, which the arrows scroll.
    page: FocusHandle,
    close: FocusHandle,
    scroll: ScrollHandle,
    scrollbar: Entity<Scrollbar>,
    overlay: Overlay,
}

impl EventEmitter<DismissEvent> for Licences {}

impl Licences {
    pub(super) fn open(text: SharedString, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let page = cx.focus_handle().tab_stop(true);
        let scroll = ScrollHandle::new();
        let overlay = Overlay::open(&page, window, cx);
        Self {
            text,
            page,
            close: cx.focus_handle(),
            scrollbar: cx.new(|_| Scrollbar::new(scroll.clone())),
            scroll,
            overlay,
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay.close(window, cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // No key gets out.
        cx.stop_propagation();
        if let Some(back) = tab_direction(&event.keystroke) {
            return cycle_focus(self.overlay.panel(), back, window, cx);
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        // What a page leaves of the one before.
        let line = px(TEXT_SM.line);
        let page = self.scroll.bounds().size.height - line;
        let end = self.scroll.max_offset().height;
        let to = match event.keystroke.key.as_str() {
            "escape" => return self.close(window, cx),
            "up" => -self.scroll.offset().y - line,
            "down" => -self.scroll.offset().y + line,
            "pageup" => -self.scroll.offset().y - page,
            "pagedown" => -self.scroll.offset().y + page,
            "home" => px(0.),
            "end" => end,
            _ => return,
        };
        let to = to.clamp(px(0.), end);
        self.scroll.set_offset(point(px(0.), -to));
        self.scrollbar.update(cx, Scrollbar::show);
        cx.notify();
    }
}

impl Render for Licences {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let scrollbar = self.scrollbar.clone();
        let ringed = shows_ring(&self.page, window, cx);
        let page = div()
            .relative()
            .flex()
            .flex_col()
            .min_h_0()
            .mt(px(SP_12))
            .rounded(px(R_MD))
            .bg(t.bg_field)
            .border(px(BORDER))
            .border_color(t.border_control)
            .child(
                div()
                    .id("page")
                    .debug_selector(|| "page".into())
                    .track_focus(&self.page)
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_scroll_wheel(move |_, _, cx| scrollbar.update(cx, Scrollbar::show))
                    .px(px(SP_12))
                    .py(px(SP_8))
                    .text(TEXT_SM)
                    .text_color(t.text_secondary)
                    .features(features_data())
                    .child(self.text.clone()),
            )
            .child(self.scrollbar.clone())
            .when(ringed, |page| {
                page.child(focus_ring(Ring::Outside, R_MD, cx).m(px(-BORDER)))
            });
        let panel = self
            .overlay
            .surface(SHEET_W, &t)
            .max_h(window.viewport_size().height - px(SHEET_WINDOW_MARGIN))
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .flex_none()
                    .text(TEXT_LG)
                    .text_color(t.text_primary)
                    .child("Licences"),
            )
            .child(page)
            .child(
                div().flex().flex_none().justify_end().mt(px(SP_20)).child(
                    Button::new("close", "Close")
                        .size(ButtonSize::Large)
                        .min_width(BUTTON_MIN_W)
                        .focus_handle(&self.close)
                        .on_press(cx.listener(|this, _, window, cx| this.close(window, cx))),
                ),
            );
        self.overlay.draw(panel, cx)
    }
}
