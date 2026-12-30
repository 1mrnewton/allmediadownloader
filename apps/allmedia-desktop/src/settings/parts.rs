//! The small pieces the settings window is drawn from, where the widgets in
//! `ui` have none to give.

use std::{cell::Cell, rc::Rc};

use gpui::{Div, Hsla, KeyDownEvent, KeyUpEvent, Window, div, prelude::*, px};

use crate::theme::{
    BORDER, SETTINGS_CONTENT_W, SETTINGS_NAV_W, SP_4, SP_8, SP_12, SP_24, TEXT_SM, TextExt, Theme,
};

// ---- text and lines --------------------------------------------------------------

/// The line between two groups of rows.
pub(super) fn divider(t: &Theme) -> Div {
    div()
        .flex_none()
        .h(px(BORDER))
        .my(px(SP_24))
        .bg(t.border_hairline)
}

/// A sentence under a control, 4 px below it.
pub(crate) fn note(text: impl IntoElement, ink: Hsla) -> Div {
    div().mt(px(SP_4)).text(TEXT_SM).text_color(ink).child(text)
}

// ---- keyboard -------------------------------------------------------------------

/// Whether Return is down since before the field that has the focus got it.
///
/// A field hears of Return as an action, which does not say that the key is
/// only held. So the press that opened a dialog would go on and answer it.
/// The window tells of its keys here, and whoever has a field asks.
#[derive(Clone, Default)]
pub(crate) struct ReturnHeld(Rc<Cell<bool>>);

impl ReturnHeld {
    /// A key went down, and no field took it: another one than Return ends
    /// the repeats of that.
    pub(super) fn key_down(&self, event: &KeyDownEvent) {
        let stroke = &event.keystroke;
        self.0
            .set(stroke.key == "enter" && !stroke.modifiers.modified());
    }

    pub(super) fn key_up(&self, event: &KeyUpEvent) {
        if event.keystroke.key == "enter" {
            self.0.set(false);
        }
    }

    /// The keys go to another window, and so does the end of this press.
    pub(super) fn forget(&self) {
        self.0.set(false);
    }

    pub(crate) fn is_on(&self) -> bool {
        self.0.get()
    }
}

// ---- room -----------------------------------------------------------------------

/// Whether the content has less room than its column can take. That is so in
/// the smallest windows, and there the wide rows move closer together.
pub(super) fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < px(SETTINGS_NAV_W + SP_24 + SETTINGS_CONTENT_W + SP_24)
}

/// Between the columns of a table.
pub(super) fn column_gap(window: &Window) -> f32 {
    if is_narrow(window) { SP_8 } else { SP_12 }
}
