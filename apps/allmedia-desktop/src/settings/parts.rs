//! The small pieces the settings window is drawn from, where the widgets in
//! `ui` have none to give.

use std::{cell::Cell, path::Path, rc::Rc};

use gpui::{
    App, BoxShadow, Div, FocusHandle, Hsla, KeyDownEvent, KeyUpEvent, Keystroke, Window, div,
    point, prelude::*, px,
};

use super::fitted::path_line;
use crate::theme::{
    BORDER, CONTROL_MD, FeaturesExt, KeyboardNav, SETTINGS_CONTENT_W, SETTINGS_NAV_W,
    SHADOW_DIALOG, SHADOW_MENU, SP_4, SP_8, SP_12, SP_24, TEXT_MD, TEXT_SM, TextExt, Theme,
    features_data,
};

// ---- surfaces -------------------------------------------------------------------

/// The surface of a menu (§4.4, level 1).
pub(super) fn floating(radius: f32, t: &Theme) -> Div {
    surface(radius, SHADOW_MENU, t.shadow_menu, t)
}

/// The surface of a dialog (§4.4, level 2).
pub(super) fn panel(radius: f32, t: &Theme) -> Div {
    surface(radius, SHADOW_DIALOG, t.shadow_dialog, t)
}

fn surface(radius: f32, (down, softness): (f32, f32), shadow: Hsla, t: &Theme) -> Div {
    div()
        .rounded(px(radius))
        .bg(t.bg_raised)
        .border(px(BORDER))
        .border_color(t.border_raised)
        .shadow(vec![BoxShadow {
            color: shadow,
            offset: point(px(0.), px(down)),
            blur_radius: px(softness),
            spread_radius: px(0.),
        }])
}

/// The line between two groups of rows.
pub(super) fn divider(t: &Theme) -> Div {
    div()
        .flex_none()
        .h(px(BORDER))
        .my(px(SP_24))
        .bg(t.border_hairline)
}

/// A sentence under a control, 4 px below it.
pub(super) fn note(text: impl IntoElement, ink: Hsla) -> Div {
    div().mt(px(SP_4)).text(TEXT_SM).text_color(ink).child(text)
}

// ---- keyboard -------------------------------------------------------------------

/// The key contexts by which `ui` knows what holds the keyboard. While one of
/// them is open the window leaves the focus alone.
pub(super) const DIALOG: &str = "Dialog";
pub(super) const MENU: &str = "Menu";

/// Whether the last move was made with the keyboard.
pub(super) fn is_keyboard_nav(cx: &App) -> bool {
    cx.try_global::<KeyboardNav>().is_some_and(|nav| nav.0)
}

/// Whether the ring of what has this focus is drawn.
pub(super) fn shows_ring(focus: &FocusHandle, window: &Window, cx: &App) -> bool {
    focus.is_focused(window) && window.is_window_active() && is_keyboard_nav(cx)
}

/// Space or Return, alone.
pub(super) fn is_press(stroke: &Keystroke) -> bool {
    matches!(stroke.key.as_str(), "space" | "enter") && !stroke.modifiers.modified()
}

/// Tab without a shortcut modifier: `Some(true)` with Shift.
pub(super) fn tab_direction(stroke: &Keystroke) -> Option<bool> {
    let m = &stroke.modifiers;
    (stroke.key == "tab" && !m.control && !m.alt && !m.platform && !m.function).then_some(m.shift)
}

/// Whether Return is down since before the field that has the focus got it.
///
/// A field hears of Return as an action, which does not say that the key is
/// only held. So the press that opened a dialog would go on and answer it.
/// The window tells of its keys here, and whoever has a field asks.
#[derive(Clone, Default)]
pub(super) struct ReturnHeld(Rc<Cell<bool>>);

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

    pub(super) fn is_on(&self) -> bool {
        self.0.get()
    }
}

/// Moves the focus to the next control inside `panel`, or the one before.
/// After the last comes the first.
pub(super) fn cycle_focus(panel: &FocusHandle, back: bool, window: &mut Window, cx: &App) {
    let before = window.focused(cx);
    let mut first = None;
    loop {
        if back {
            window.focus_prev();
        } else {
            window.focus_next();
        }
        let now = window.focused(cx);
        if now.as_ref().is_some_and(|now| panel.contains(now, window)) {
            return;
        }
        // All the way round without a stop inside.
        if now.is_none() || now == first {
            if let Some(before) = before {
                window.focus(&before);
            }
            return;
        }
        first = first.or(now);
    }
}

// ---- paths ----------------------------------------------------------------------

/// A path that is not typed but chosen (§5.8): shortened in the middle, and
/// 8 px after it the button that opens the system's picker. Without a path,
/// `none` says why.
pub(super) fn path_field(
    path: Option<&Path>,
    none: &'static str,
    choose: impl IntoElement,
    t: &Theme,
) -> Div {
    let text = match path {
        Some(path) => div()
            .min_w_0()
            .features(features_data())
            .text_color(t.text_secondary)
            .child(path_line("path", path)),
        None => div()
            .flex_none()
            .whitespace_nowrap()
            .text_color(t.text_tertiary)
            .child(none),
    };
    div()
        .flex()
        .items_center()
        .min_w_0()
        .h(px(CONTROL_MD))
        .gap(px(SP_8))
        .text(TEXT_MD)
        .child(text)
        .child(div().flex_none().child(choose))
}

/// Whether the content has less room than its column can take. That is so in
/// the smallest windows, and there the wide rows move closer together.
pub(super) fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < px(SETTINGS_NAV_W + SP_24 + SETTINGS_CONTENT_W + SP_24)
}

/// Between the columns of a table.
pub(super) fn column_gap(window: &Window) -> f32 {
    if is_narrow(window) { SP_8 } else { SP_12 }
}
