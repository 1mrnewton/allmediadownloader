//! Controls that hold a choice (§5.8): checkbox, radio buttons, segmented
//! control. There is no toggle switch: a setting that is on or off is a
//! checkbox. They show the value they are given; the caller keeps it and is
//! told of a change.

use std::rc::Rc;

use gpui::{
    App, ClickEvent, Div, ElementId, FocusHandle, Hsla, IntoElement, SharedString, Stateful,
    Window, div, prelude::*, px,
};

use super::{
    button::hover_label,
    focus::{control_focus, is_space, on_press, ring},
    mark,
};
use crate::theme::{
    BORDER, CHECK_DASH, CHECKBOX, CONTROL_MD, CONTROL_SM, R_MD, R_SM, RADIO_DOT, Ring, SP_2, SP_4,
    SP_8, SP_12, TEXT_MD, TEXT_MD_STRONG, TextExt, Theme,
};

/// The hover group of a checkbox or radio line, and of a [`row`] in a list:
/// the pointer anywhere on the line marks the edge of its box.
///
/// [`row`]: super::rows::row
pub(super) const LINE: &str = "choice-line";
/// The same for one segment of a segmented control and its label.
const SEGMENT: &str = "segment";

type Change<T> = Box<dyn Fn(&T, &mut Window, &mut App)>;

/// What a checkbox shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Check {
    #[default]
    Off,
    On,
    /// Some of the things it stands for are on.
    Mixed,
}

impl Check {
    /// What a press makes of it. A mixed box is turned on.
    fn pressed(self) -> bool {
        self != Self::On
    }
}

impl From<bool> for Check {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

/// A box with a label. The whole line is the target.
#[derive(IntoElement)]
pub(crate) struct Checkbox {
    id: ElementId,
    label: SharedString,
    check: Check,
    disabled: bool,
    focus: Option<FocusHandle>,
    on_change: Option<Change<bool>>,
}

impl Checkbox {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        check: impl Into<Check>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            check: check.into(),
            disabled: false,
            focus: None,
            on_change: None,
        }
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn focus_handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// Is told the new value on a click, and on Space while it has the focus.
    pub(crate) fn on_change(
        mut self,
        change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Box::new(change));
        self
    }
}

impl RenderOnce for Checkbox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = Theme::of(cx);
        let (check, enabled) = (self.check, !self.disabled);
        let focus = control_focus(&self.id, self.focus, enabled, window, cx);
        let square = check_box(check, enabled, &t).children(ring(
            &focus,
            Ring::Outside,
            R_SM,
            BORDER,
            window,
            cx,
        ));
        let press = self.on_change.filter(|_| enabled).map(|change| {
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                change(&check.pressed(), window, cx);
            }
        });
        let line = line(self.id, square, self.label, enabled, &t);
        on_press(line, is_space, press).track_focus(&focus)
    }
}

/// The line of a checkbox or a radio button: its box, then its label. A
/// label that is too long for the room goes on below, and the box stays with
/// its first line.
fn line(
    id: ElementId,
    choice_box: Div,
    label: SharedString,
    enabled: bool,
    t: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .group(LINE)
        .flex()
        .min_w_0()
        .items_start()
        .gap(px(SP_8))
        .text(TEXT_MD)
        .text_color(if enabled {
            t.text_primary
        } else {
            t.text_disabled
        })
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(CONTROL_SM))
                .child(choice_box),
        )
        // One line of the label is as high as the box's place.
        .child(div().min_w_0().py(px(SP_2)).child(label))
}

/// The box of a checkbox without its label, for a row that is ticked as a
/// whole: a [`row`](super::rows::row) of a list. The row has the focus and
/// takes the press.
pub(crate) fn check_box(check: Check, enabled: bool, t: &Theme) -> Div {
    let ink = on_choice(enabled, t);
    let square = choice_box(R_SM, check != Check::Off, enabled, t);
    match check {
        Check::Off => square,
        Check::On => square.child(mark("mark-done", ink)),
        Check::Mixed => {
            let (width, height) = CHECK_DASH;
            square.child(div().w(px(width)).h(px(height)).bg(ink))
        }
    }
}

/// The circle of a radio button without its label, for a row that is chosen
/// as a whole.
pub(crate) fn radio(chosen: bool, enabled: bool, t: &Theme) -> Div {
    let dot = div().size(px(RADIO_DOT)).rounded_full();
    choice_box(RADIO_R, chosen, enabled, t)
        .when(chosen, |circle| circle.child(dot.bg(on_choice(enabled, t))))
}

/// The colour of the tick, the dash and the dot.
fn on_choice(enabled: bool, t: &Theme) -> Hsla {
    if enabled {
        t.text_on_accent
    } else {
        t.text_disabled
    }
}

/// What makes the box a circle: half its size.
const RADIO_R: f32 = CHECKBOX / 2.;

/// The 16 px box or circle.
fn choice_box(radius: f32, filled: bool, enabled: bool, t: &Theme) -> Div {
    let strong = t.border_strong;
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(CHECKBOX))
        .rounded(px(radius))
        .border(px(BORDER))
        .map(|b| match (enabled, filled) {
            // All accent: it has no edge to change under the pointer.
            (true, true) => b.bg(t.accent).border_color(t.accent),
            (true, false) => b
                .bg(t.bg_field)
                .border_color(t.border_control)
                .group_hover(LINE, move |s| s.border_color(strong)),
            (false, _) => b.bg(t.bg_field).border_color(t.border_hairline),
        })
}

/// One choice out of a few, one under the other. The group is one tab stop.
/// The arrow keys move the choice, and Space takes the first one when nothing
/// is chosen yet.
#[derive(IntoElement)]
pub(crate) struct RadioGroup {
    id: ElementId,
    options: Vec<SharedString>,
    chosen: Option<usize>,
    disabled: bool,
    focus: Option<FocusHandle>,
    on_change: Option<Change<usize>>,
}

impl RadioGroup {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        options: impl IntoIterator<Item = impl Into<SharedString>>,
        chosen: Option<usize>,
    ) -> Self {
        Self {
            id: id.into(),
            options: options.into_iter().map(Into::into).collect(),
            chosen,
            disabled: false,
            focus: None,
            on_change: None,
        }
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn focus_handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// Is told the place of the new choice.
    pub(crate) fn on_change(
        mut self,
        change: impl Fn(&usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Box::new(change));
        self
    }
}

impl RenderOnce for RadioGroup {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = Theme::of(cx);
        let (chosen, enabled, len) = (self.chosen, !self.disabled, self.options.len());
        let focus = control_focus(&self.id, self.focus, enabled, window, cx);
        let change = self.on_change.filter(|_| enabled).map(Rc::new);
        let ringed = chosen.unwrap_or(0);

        let lines: Vec<_> = self
            .options
            .into_iter()
            .enumerate()
            .map(|(ix, label)| {
                let on = chosen == Some(ix);
                let circle = radio(on, enabled, &t).when(ix == ringed, |circle| {
                    circle.children(ring(&focus, Ring::Outside, RADIO_R, BORDER, window, cx))
                });
                line(ix.into(), circle, label, enabled, &t).when_some(
                    change.clone(),
                    |line, change| {
                        line.on_click(move |_, window, cx| {
                            if !on {
                                change(&ix, window, cx);
                            }
                        })
                    },
                )
            })
            .collect();

        div()
            .id(self.id)
            .track_focus(&focus)
            .flex()
            .flex_col()
            .min_w_0()
            .items_start()
            .gap(px(SP_4))
            .when_some(change, |group, change| {
                group.on_key_down(move |event, window, cx| {
                    let next = match event.keystroke.key.as_str() {
                        _ if event.keystroke.modifiers.modified() => return,
                        "up" | "left" => step(chosen, len, false, true),
                        "down" | "right" => step(chosen, len, true, true),
                        "space" => chosen.or(Some(0)),
                        _ => return,
                    };
                    cx.stop_propagation();
                    if let Some(next) = next.filter(|next| Some(*next) != chosen) {
                        change(&next, window, cx);
                    }
                })
            })
            .children(lines)
    }
}

/// Two to four exclusive choices side by side, such as System, Light, Dark.
/// It is one tab stop; Left and Right move the choice and stop at the ends.
#[derive(IntoElement)]
pub(crate) struct Segmented {
    id: ElementId,
    options: Vec<SharedString>,
    chosen: usize,
    disabled: bool,
    focus: Option<FocusHandle>,
    on_change: Option<Change<usize>>,
}

impl Segmented {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        options: impl IntoIterator<Item = impl Into<SharedString>>,
        chosen: usize,
    ) -> Self {
        Self {
            id: id.into(),
            options: options.into_iter().map(Into::into).collect(),
            chosen,
            disabled: false,
            focus: None,
            on_change: None,
        }
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(crate) fn focus_handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// Is told the place of the new choice.
    pub(crate) fn on_change(
        mut self,
        change: impl Fn(&usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Box::new(change));
        self
    }
}

impl RenderOnce for Segmented {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = Theme::of(cx);
        let (chosen, enabled, len) = (self.chosen, !self.disabled, self.options.len());
        let focus = control_focus(&self.id, self.focus, enabled, window, cx);
        let change = self.on_change.filter(|_| enabled).map(Rc::new);
        let edge = if enabled {
            t.border_control
        } else {
            t.border_hairline
        };

        let segments: Vec<_> = self
            .options
            .into_iter()
            .enumerate()
            .map(|(ix, label)| {
                segment(
                    ix,
                    label,
                    ix == chosen,
                    enabled,
                    (ix == 0, ix + 1 == len),
                    edge,
                    &t,
                )
                .when_some(change.clone(), |segment, change| {
                    segment.on_click(move |_, window, cx| {
                        if ix != chosen {
                            change(&ix, window, cx);
                        }
                    })
                })
            })
            .collect();

        div()
            .id(self.id)
            .track_focus(&focus)
            .relative()
            .flex()
            .flex_none()
            .h(px(CONTROL_MD))
            .rounded(px(R_MD))
            .border(px(BORDER))
            .border_color(edge)
            .when_some(change, |group, change| {
                group.on_key_down(move |event, window, cx| {
                    let next = match event.keystroke.key.as_str() {
                        _ if event.keystroke.modifiers.modified() => return,
                        "left" => step(Some(chosen), len, false, false),
                        "right" => step(Some(chosen), len, true, false),
                        _ => return,
                    };
                    cx.stop_propagation();
                    if let Some(next) = next.filter(|next| *next != chosen) {
                        change(&next, window, cx);
                    }
                })
            })
            .children(segments)
            .children(ring(&focus, Ring::Outside, R_MD, BORDER, window, cx))
    }
}

fn segment(
    ix: usize,
    label: SharedString,
    chosen: bool,
    enabled: bool,
    (first, last): (bool, bool),
    divider: Hsla,
    t: &Theme,
) -> Stateful<Div> {
    let (hover, pressed) = (t.fill_hover, t.fill_pressed);
    let text = if enabled && !chosen {
        hover_label(SEGMENT, label.clone(), |l| l.text_color(t.text_primary))
    } else {
        div().child(label.clone())
    };
    // Inside the outline's own curve.
    let corner = px(R_MD - BORDER);
    div()
        .id(ix)
        .group(SEGMENT)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h_full()
        .px(px(SP_12))
        .when(first, |s| s.rounded_l(corner))
        .when(last, |s| s.rounded_r(corner))
        .when(!first, |s| s.border_l(px(BORDER)).border_color(divider))
        .whitespace_nowrap()
        .map(|s| match (enabled, chosen) {
            (false, _) => s.text_color(t.text_disabled),
            (true, true) => s.text_color(t.text_primary),
            (true, false) => s
                .text_color(t.text_secondary)
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed)),
        })
        .when(chosen, |s| s.bg(pressed))
        // The chosen label is heavier and so wider. Every segment keeps room
        // for that, so the control does not change its width with the choice.
        .child(div().invisible().text(TEXT_MD_STRONG).child(label))
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .text(if chosen { TEXT_MD_STRONG } else { TEXT_MD })
                .child(text),
        )
}

/// The place after `at`, or before it, among `len`. With nothing chosen, the
/// first or the last. At an end it goes round, or stays.
pub(super) fn step(at: Option<usize>, len: usize, forward: bool, round: bool) -> Option<usize> {
    let last = len.checked_sub(1)?;
    Some(match (at, forward) {
        (None, true) => 0,
        (None, false) => last,
        (Some(at), true) if at >= last => {
            if round {
                0
            } else {
                last
            }
        }
        (Some(at), true) => at + 1,
        (Some(0), false) => {
            if round {
                last
            } else {
                0
            }
        }
        (Some(at), false) => at - 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_turns_a_mixed_box_on() {
        assert!(Check::Off.pressed());
        assert!(Check::Mixed.pressed());
        assert!(!Check::On.pressed());
        assert_eq!(Check::from(true), Check::On);
    }

    #[test]
    fn a_step_goes_round_or_stops() {
        assert_eq!(step(Some(0), 3, true, true), Some(1));
        assert_eq!(step(Some(2), 3, true, true), Some(0));
        assert_eq!(step(Some(0), 3, false, true), Some(2));
        assert_eq!(step(Some(2), 3, true, false), Some(2));
        assert_eq!(step(Some(0), 3, false, false), Some(0));
        assert_eq!(step(None, 3, true, true), Some(0));
        assert_eq!(step(None, 3, false, true), Some(2));
        assert_eq!(step(None, 0, true, true), None);
    }
}
