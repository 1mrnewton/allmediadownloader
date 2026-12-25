//! The pieces the sheet is drawn from. The format sheet has the same ones for
//! itself, in `sheet::parts` and `sheet::list`; these are as small as this
//! sheet needs them, until both sheets share one set.

use std::{cell::Cell, ops::Range, rc::Rc};

use gpui::{
    AnyElement, App, BoxShadow, Div, ElementId, FocusHandle, Hsla, IntoElement, Keystroke, Pixels,
    ScrollHandle, SharedString, Stateful, Window, canvas, div, point, prelude::*, px, size,
};

use super::names;
use crate::{
    theme::{
        BORDER, CHECK_DASH, CHECKBOX, CONTROL_SM, GROUP_LABEL_H, KeyboardNav, MARK, R_LG, R_MD,
        R_SM, Ring, SHADOW_DIALOG, SP_8, SP_12, TABLE_ROW_H, TEXT_FIT_SLACK, TEXT_MD, TEXT_SM,
        TEXT_SM_STRONG, TextExt, Theme, focus_ring,
    },
    ui::{Check, TooltipExt, cut_text, floating, icon, mark},
};

// ---- surfaces and lines ---------------------------------------------------------

/// The surface of a sheet (§4.4, level 2).
pub(super) fn panel(t: &Theme) -> Div {
    let (down, softness) = SHADOW_DIALOG;
    floating(R_LG, t).shadow(vec![BoxShadow {
        color: t.shadow_dialog,
        offset: point(px(0.), px(down)),
        blur_radius: px(softness),
        spread_radius: px(0.),
    }])
}

/// The name of a group of rows, and what belongs at its right edge.
pub(super) fn section(name: &'static str, right: String, t: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .h(px(GROUP_LABEL_H))
        .px(px(SP_8))
        .text_color(t.text_tertiary)
        .child(div().text(TEXT_SM_STRONG).child(name))
        .child(div().text(TEXT_SM).child(right))
}

/// A sheet message (§5.10.3).
pub(super) fn message(danger: bool, text: String, t: &Theme) -> Div {
    let (sign, ground, ink) = if danger {
        ("failed", t.danger_subtle, t.state_failed)
    } else {
        ("warning", t.warning_subtle, t.state_warning)
    };
    const LINES: usize = 2;
    // Level with the first line.
    let sign = div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(TEXT_MD.line))
        .child(icon(sign, ink));
    div()
        .flex()
        .flex_none()
        .gap(px(SP_8))
        .mb(px(SP_8))
        .px(px(SP_12))
        .py(px(SP_8))
        .rounded(px(R_MD))
        .bg(ground)
        .text(TEXT_MD)
        .text_color(t.text_primary)
        .child(sign)
        .child(cut_text("message", text, LINES).flex_1())
}

// ---- rows -----------------------------------------------------------------------

/// The hover groups of a row and of the arrow in it.
const ROW: &str = "torrent-row";
const ARROW: &str = "torrent-arrow";

/// A row of the list. The whole of it is the target.
pub(super) fn row(id: impl Into<ElementId>, ringed: bool, t: &Theme, cx: &App) -> Stateful<Div> {
    let (hover, pressed) = (t.fill_hover, t.fill_pressed);
    div()
        .id(id)
        .group(ROW)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .h(px(TABLE_ROW_H))
        .px(px(SP_8))
        .rounded(px(R_MD))
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .when(ringed, |row| row.child(focus_ring(Ring::Inside, R_MD, cx)))
}

/// The box of a checkbox without its label (§5.8).
pub(super) fn check_box(check: Check, t: &Theme) -> Div {
    let ink = t.text_on_accent;
    let strong = t.border_strong;
    let square = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(CHECKBOX))
        .rounded(px(R_SM))
        .border(px(BORDER));
    let filled = |square: Div| square.bg(t.accent).border_color(t.accent);
    match check {
        Check::Off => square
            .bg(t.bg_field)
            .border_color(t.border_control)
            .group_hover(ROW, move |s| s.border_color(strong)),
        Check::On => filled(square).child(mark("mark-done", ink)),
        Check::Mixed => {
            let (width, height) = CHECK_DASH;
            filled(square).child(div().w(px(width)).h(px(height)).bg(ink))
        }
    }
}

/// The arrow that opens and closes a folder. A press on it is not a press on
/// the row. The 12 px glyph begins where the row's content does, and its 24 px
/// square reaches out of that evenly.
pub(super) fn arrow(open: bool, t: &Theme) -> Stateful<Div> {
    let glyph = if open {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let around = (CONTROL_SM - MARK) / 2.;
    let (hover, pressed, strong) = (t.fill_hover, t.fill_pressed, t.text_primary);
    div()
        .id("arrow")
        .group(ARROW)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(CONTROL_SM))
        .ml(px(-around))
        .mr(px(around))
        .rounded(px(R_MD))
        .block_mouse_except_scroll()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(mark(glyph, t.text_secondary).group_hover(ARROW, move |s| s.text_color(strong)))
}

/// A name on one line, cut in the middle where it does not fit, and then
/// whole in a tooltip. It takes the room its row has left.
pub(super) fn name_line(name: SharedString, ink: Hsla) -> Div {
    // Known only when the row has been laid out.
    let line = canvas(
        move |bounds, window, cx| {
            // Layout rounds sizes, and a text must not be cut for that.
            let room = bounds.size.width.ceil() * TEXT_FIT_SLACK;
            let shape = |text: SharedString| {
                let style = window.text_style();
                let run = style.to_run(text.len());
                let size = style.font_size.to_pixels(window.rem_size());
                window.text_system().shape_line(text, size, &[run], None)
            };
            let fits = |text: &str| shape(text.to_owned().into()).width <= room;
            let shown = names::middle(&name, fits);
            let line = shape(shown.clone().into());
            let tip = (name != shown).then(|| {
                let tip = div().id("name").size_full().tip(name);
                let mut tip = tip.into_any_element();
                tip.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
                tip
            });
            (line, tip)
        },
        |bounds, (line, tip), window, cx| {
            // Failing to draw one glyph is no reason to stop.
            let _ = line.paint(bounds.origin, window.line_height(), window, cx);
            if let Some(mut tip) = tip {
                tip.paint(window, cx);
            }
        },
    );
    div()
        .flex_1()
        .min_w_0()
        .h(px(TEXT_MD.line))
        .text(TEXT_MD)
        .text_color(ink)
        .child(line.size_full())
}

/// The room of `count` rows, of which only those in sight are drawn. `draw`
/// gives the rows of a range.
///
/// gpui's `uniform_list` does the same but scrolls by itself, and in a sheet
/// the body is the only thing that scrolls (§5.10).
pub(super) fn rows(
    count: usize,
    draw: impl Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
) -> impl IntoElement {
    let height = px(TABLE_ROW_H);
    canvas(
        move |bounds, window, cx| {
            let seen = window.content_mask().bounds;
            let range = in_sight(
                seen.top() - bounds.top(),
                seen.bottom() - bounds.top(),
                count,
            );
            let room = size(bounds.size.width, height).map(Into::into);
            let mut rows = draw(range.clone(), window, cx);
            for (row, ix) in rows.iter_mut().zip(range) {
                row.layout_as_root(room, window, cx);
                let down = point(px(0.), height * ix as f32);
                row.prepaint_at(bounds.origin + down, window, cx);
            }
            rows
        },
        |_, rows, window, cx| {
            for mut row in rows {
                row.paint(window, cx);
            }
        },
    )
    .flex_none()
    .w_full()
    .h(height * count as f32)
}

/// The rows between two heights, counted from the top of the first row.
fn in_sight(top: Pixels, bottom: Pixels, count: usize) -> Range<usize> {
    let row_at = |y: Pixels| (y / px(TABLE_ROW_H)).max(0.);
    let first = (row_at(top).floor() as usize).min(count);
    let end = (row_at(bottom).ceil() as usize).min(count);
    first..end.max(first)
}

/// The top of a group of rows in a body that scrolls, as if it were not
/// scrolled.
pub(super) type Place = Rc<Cell<Pixels>>;

/// An unseen child that notes where the group it stands in begins.
pub(super) fn place(group: &Place, scroll: &ScrollHandle) -> impl IntoElement + use<> {
    let (group, scroll) = (group.clone(), scroll.clone());
    canvas(
        move |bounds, _, _| group.set(bounds.top() - scroll.bounds().top() - scroll.offset().y),
        |_, (), _, _| (),
    )
    .absolute()
    .inset_0()
}

// ---- keyboard -------------------------------------------------------------------

/// The key context by which `ui` knows that a dialog or a sheet holds the
/// keyboard, so that the window behind leaves the focus alone.
pub(super) const DIALOG: &str = "Dialog";

/// Whether the ring of what has this focus is drawn.
pub(super) fn shows_ring(focus: &FocusHandle, window: &Window, cx: &App) -> bool {
    let keyboard = cx.try_global::<KeyboardNav>().is_some_and(|nav| nav.0);
    keyboard && focus.is_focused(window) && window.is_window_active()
}

/// Tab without a shortcut modifier: `Some(true)` with Shift.
pub(super) fn tab_direction(stroke: &Keystroke) -> Option<bool> {
    let m = &stroke.modifiers;
    (stroke.key == "tab" && !m.control && !m.alt && !m.platform && !m.function).then_some(m.shift)
}

/// Moves the focus to the next control inside `panel`, or the one before.
/// After the last comes the first.
pub(super) fn cycle_focus(panel: &FocusHandle, back: bool, window: &mut Window, cx: &App) {
    let mut first = None;
    loop {
        if back {
            window.focus_prev();
        } else {
            window.focus_next();
        }
        let now = window.focused(cx);
        let inside = now.as_ref().is_some_and(|now| panel.contains(now, window));
        // The window goes round too. A second time would find nothing new.
        if inside || now.is_none() || now == first {
            return;
        }
        first = first.or(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_rows_in_sight_count() {
        let rows = |top: f32, bottom: f32| {
            let row = |row: f32| px(row * TABLE_ROW_H);
            in_sight(row(top), row(bottom), 1000)
        };
        assert_eq!(rows(0., 5.), 0..5);
        // Partly in sight at both edges.
        assert_eq!(rows(0.5, 5.5), 0..6);
        // Below what comes before them, at the end, and out of sight.
        assert_eq!(rows(-3., 2.), 0..2);
        assert_eq!(rows(997.5, 1010.), 997..1000);
        assert_eq!(rows(-9., -2.), 0..0);
        assert_eq!(rows(1000., 1005.), 1000..1000);
    }
}
