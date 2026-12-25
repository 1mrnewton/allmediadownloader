//! The pieces the sheet is drawn from, where the widgets in `ui` have none
//! to give: rows whose whole width is the target, with a radio button or a
//! checkbox in them, the button that opens the formats table, and the keys
//! that stay inside the sheet.

use gpui::{
    App, BoxShadow, ClickEvent, Div, ElementId, FocusHandle, Hsla, ImgResourceLoader, IntoElement,
    KeyDownEvent, Keystroke, ObjectFit, RenderImage, Resource, SharedString, Stateful, Window, div,
    img, point, prelude::*, px,
};
use std::sync::Arc;

use super::offer::{Picture, Reason};
use crate::{
    theme::{
        BORDER, CHECK_DASH, CHECKBOX, CONTROL_SM, KeyboardNav, R_LG, R_MD, R_SM, RADIO_DOT, Ring,
        SHADOW_DIALOG, SP_4, SP_8, SP_12, TEXT_MD, TEXT_SM, TEXT_SM_STRONG, THUMB, TextExt, Theme,
        focus_ring,
    },
    ui::{Check, TagKind, cut_text, icon, mark, tag},
};

/// The hover group of a row: the pointer anywhere on it marks the edge of its
/// radio button or box.
const ROW: &str = "sheet-row";
/// The same for the button over the formats table.
const DISCLOSURE: &str = "disclosure";

/// The surface of a sheet (§4.4, level 2).
pub(super) fn panel(t: &Theme) -> Div {
    let (down, softness) = SHADOW_DIALOG;
    div()
        .rounded(px(R_LG))
        .bg(t.bg_raised)
        .border(px(BORDER))
        .border_color(t.border_raised)
        .shadow(vec![BoxShadow {
            color: t.shadow_dialog,
            offset: point(px(0.), px(down)),
            blur_radius: px(softness),
            spread_radius: px(0.),
        }])
}

/// A row of the sheet: a preset, a format or a video. The whole of it is the
/// target. One that is not available does nothing and looks it.
pub(super) fn row(
    id: impl Into<ElementId>,
    height: f32,
    available: bool,
    ringed: bool,
    t: &Theme,
    cx: &App,
) -> Stateful<Div> {
    let (hover, pressed) = (t.fill_hover, t.fill_pressed);
    div()
        .id(id)
        .group(ROW)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .h(px(height))
        .px(px(SP_8))
        .rounded(px(R_MD))
        .when(available, |row| {
            row.hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed))
        })
        .when(ringed, |row| row.child(focus_ring(Ring::Inside, R_MD, cx)))
}

/// A radio button without a label (§5.8).
pub(super) fn radio(on: bool, available: bool, t: &Theme) -> Div {
    let dot = div()
        .size(px(RADIO_DOT))
        .rounded_full()
        .bg(ink(available, t));
    choice_box(on, available, t)
        .rounded_full()
        .when(on, |circle| circle.child(dot))
}

/// The box of a checkbox without its label (§5.8).
pub(super) fn check_box(check: Check, available: bool, t: &Theme) -> Div {
    let ink = ink(available, t);
    let square = choice_box(check != Check::Off, available, t).rounded(px(R_SM));
    match check {
        Check::Off => square,
        Check::On => square.child(mark("mark-done", ink)),
        Check::Mixed => {
            let (width, height) = CHECK_DASH;
            square.child(div().w(px(width)).h(px(height)).bg(ink))
        }
    }
}

fn ink(available: bool, t: &Theme) -> Hsla {
    if available {
        t.text_on_accent
    } else {
        t.text_disabled
    }
}

fn choice_box(filled: bool, available: bool, t: &Theme) -> Div {
    let strong = t.border_strong;
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(CHECKBOX))
        .border(px(BORDER))
        .map(|b| match (available, filled) {
            (true, true) => b.bg(t.accent).border_color(t.accent),
            (true, false) => b
                .bg(t.bg_field)
                .border_color(t.border_control)
                .group_hover(ROW, move |s| s.border_color(strong)),
            (false, _) => b.bg(t.bg_field).border_color(t.border_hairline),
        })
}

/// Why a row can't be chosen, in place of its facts.
pub(super) fn reason(reason: &Reason, t: &Theme) -> Div {
    match reason {
        Reason::NeedsFfmpeg => tag(TagKind::Warning, "Needs ffmpeg", t),
        Reason::Protected => tag(TagKind::Danger, "DRM-protected", t),
        Reason::Other(text) => div()
            .flex_none()
            .text(TEXT_SM)
            .text_color(t.text_disabled)
            .whitespace_nowrap()
            .child(text.clone()),
    }
}

/// The name of a group of rows, with what belongs at its right edge. It
/// begins where the content of the rows begins.
pub(super) fn section(name: &'static str, right: Option<SharedString>, t: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .h(px(crate::theme::GROUP_LABEL_H))
        .px(px(SP_8))
        .text_color(t.text_tertiary)
        .child(div().text(TEXT_SM_STRONG).child(name))
        .children(right.map(|right| div().text(TEXT_SM).child(right)))
}

/// The quiet button that opens and closes a part of the sheet, with a 12 px
/// chevron that says which it is.
pub(super) fn disclosure(
    id: &'static str,
    label: SharedString,
    open: bool,
    focus: &FocusHandle,
    press: impl Fn(&mut Window, &mut App) + Clone + 'static,
    window: &Window,
    cx: &App,
) -> Stateful<Div> {
    let t = Theme::of(cx);
    let (hover, pressed) = (t.fill_hover, t.fill_pressed);
    // A text takes no colour from a hover style in gpui, so both looks are
    // here, one over the other, and one of them is seen.
    let look = |ink: Hsla| {
        let chevron = if open {
            "chevron-down"
        } else {
            "chevron-right"
        };
        div()
            .flex()
            .items_center()
            .gap(px(SP_4))
            .text_color(ink)
            .child(mark(chevron, ink))
            .child(label.clone())
    };
    let click = press.clone();
    div()
        .id(id)
        .group(DISCLOSURE)
        .track_focus(focus)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .h(px(CONTROL_SM))
        .px(px(SP_8))
        .rounded(px(R_MD))
        .text(TEXT_SM_STRONG)
        .whitespace_nowrap()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .on_click(move |event: &ClickEvent, window, cx| {
            // gpui's keyboard click comes when the key goes up again.
            if !event.is_keyboard() {
                click(window, cx);
            }
        })
        .on_key_down(move |event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "space" && !event.keystroke.modifiers.modified() {
                cx.stop_propagation();
                if !event.is_held {
                    press(window, cx);
                }
            }
        })
        .child(look(t.text_secondary).group_hover(DISCLOSURE, |s| s.invisible()))
        .child(
            look(t.text_primary)
                .absolute()
                .inset_0()
                .px(px(SP_8))
                .invisible()
                .group_hover(DISCLOSURE, |s| s.visible()),
        )
        .when(shows_ring(focus, window, cx), |b| {
            b.child(focus_ring(Ring::Outside, R_MD, cx))
        })
}

/// A sheet message (§5.10.3).
pub(super) fn message(danger: bool, text: String, t: &Theme) -> Div {
    let (name, ground, ink) = if danger {
        ("failed", t.danger_subtle, t.state_failed)
    } else {
        ("warning", t.warning_subtle, t.state_warning)
    };
    const LINES: usize = 2;
    div()
        .flex()
        .flex_none()
        .items_start()
        .gap(px(SP_8))
        .mb(px(SP_8))
        .px(px(SP_12))
        .py(px(SP_8))
        .rounded(px(R_MD))
        .bg(ground)
        .text(TEXT_MD)
        .text_color(t.text_primary)
        .child(
            // Level with the first line.
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(TEXT_MD.line))
                .child(icon(name, ink)),
        )
        .child(cut_text("message", text, LINES).flex_1())
}

/// The picture in the header, once it is there. While it loads, and when it
/// can't be read, it takes no room.
pub(super) fn thumbnail(
    picture: &Picture,
    t: &Theme,
    window: &mut Window,
    cx: &mut App,
) -> Option<impl IntoElement + use<>> {
    let (width, height) = THUMB;
    let image: Arc<RenderImage> = match picture {
        Picture::Bytes(image) => image.clone().use_render_image(window, cx)?,
        Picture::File(path) => {
            let file = Resource::Path(path.as_path().into());
            window.use_asset::<ImgResourceLoader>(&file, cx)?.ok()?
        }
    };
    // gpui rounds the picture before it is cut to its frame, which leaves the
    // corners of a taller or wider one square. A frame in the colour of the
    // sheet, just outside, covers them.
    let corners = div()
        .absolute()
        .inset(px(-R_SM))
        .border(px(R_SM))
        .rounded(px(R_SM + R_SM))
        .border_color(t.bg_raised);
    Some(
        div()
            .relative()
            .flex_none()
            .w(px(width))
            .h(px(height))
            .child(
                div()
                    .size_full()
                    .overflow_hidden()
                    .child(img(image).size_full().object_fit(ObjectFit::Cover)),
            )
            .child(corners),
    )
}

// ---- keyboard -----------------------------------------------------------------

/// The key contexts by which `ui` knows what holds the keyboard. The sheet
/// carries that of a dialog, so the window behind leaves the focus alone.
pub(super) const DIALOG: &str = "Dialog";
const MENU: &str = "Menu";

/// Whether the ring of what has this focus is drawn.
pub(super) fn shows_ring(focus: &FocusHandle, window: &Window, cx: &App) -> bool {
    focus.is_focused(window)
        && window.is_window_active()
        && cx.try_global::<KeyboardNav>().is_some_and(|nav| nav.0)
}

/// Whether a menu has the keyboard.
pub(super) fn in_menu(window: &Window) -> bool {
    has_context(window, MENU)
}

/// Whether a menu or a dialog has it.
pub(super) fn is_held(window: &Window) -> bool {
    in_menu(window) || has_context(window, DIALOG)
}

fn has_context(window: &Window, name: &str) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains(name))
}

/// Tab without a shortcut modifier: `Some(true)` with Shift.
pub(super) fn tab_direction(stroke: &Keystroke) -> Option<bool> {
    let m = &stroke.modifiers;
    (stroke.key == "tab" && !m.control && !m.alt && !m.platform && !m.function).then_some(m.shift)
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
