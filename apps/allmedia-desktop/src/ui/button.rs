//! Buttons (§5.7).
//!
//! [`Button`] and [`IconButton`] are whole controls: they take the focus,
//! show the ring, answer Space and Return and carry a tooltip.
//! [`primary_button`] gives the bare box of a button to a caller that adds
//! its own `on_click`; it is not a tab stop.

use gpui::{
    App, ClickEvent, CursorStyle, Div, ElementId, FocusHandle, Hsla, IntoElement, SharedString,
    Stateful, Window, div, prelude::*, px,
};

use super::{
    focus::{ClickHandler, control_focus, is_press, on_press, ring},
    icon::{icon, spinner},
    tooltip::{TooltipExt, tip_text},
};
use crate::theme::{
    BORDER, BUTTON_PRIMARY_MIN_W, CONTROL_LG, CONTROL_MD, CONTROL_SM, MARK, R_MD, Ring, SP_4, SP_6,
    SP_8, SP_12, SP_16, TEXT_MD_HEAVY, TEXT_MD_STRONG, TEXT_SM_STRONG, TextExt, TextToken, Theme,
};

/// The hover group of an icon button, so its glyph can follow the hover.
const ICON_BUTTON: &str = "icon-button";
/// The same for the icon of a button with a label.
const BUTTON: &str = "button";

/// The least room between a spinner or its label and the edge of the button.
const BUSY_SIDE: f32 = SP_6;

/// What a button is for. One primary in a region; danger only where files are
/// deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonKind {
    Primary,
    Secondary,
    /// No box at rest: low-weight actions inside panes and bars.
    Quiet,
    Danger,
    /// No box at all: inside sentences and toasts.
    Link,
}

impl ButtonKind {
    /// Whether it shows that it works. The others have no such look in the
    /// design.
    fn can_spin(self) -> bool {
        !matches!(self, Self::Quiet | Self::Link)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonSize {
    /// Rows, banners and toasts.
    Small,
    /// Settings and panes.
    Default,
    /// Toolbar, dialogs and sheets.
    Large,
}

impl ButtonSize {
    fn height(self) -> f32 {
        match self {
            Self::Small => CONTROL_SM,
            Self::Default => CONTROL_MD,
            Self::Large => CONTROL_LG,
        }
    }

    fn side(self) -> f32 {
        match self {
            Self::Small => SP_8,
            Self::Default => SP_12,
            Self::Large => SP_16,
        }
    }

    /// Between a spinner and the label.
    fn busy_gap(self) -> f32 {
        match self {
            Self::Small => SP_4,
            Self::Default | Self::Large => SP_6,
        }
    }

    /// The side padding of a button that can be busy. Its width stays the same
    /// while it is, so the spinner has its place from the beginning: with it,
    /// [`BUSY_SIDE`] is left at both sides.
    fn busy_side(self) -> f32 {
        self.side().max((MARK + self.busy_gap()) / 2. + BUSY_SIDE)
    }

    fn text(self, kind: ButtonKind) -> TextToken {
        let filled = matches!(kind, ButtonKind::Primary | ButtonKind::Danger);
        match self {
            Self::Small => TEXT_SM_STRONG,
            Self::Large if filled => TEXT_MD_HEAVY,
            Self::Default | Self::Large => TEXT_MD_STRONG,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Busy,
    Disabled,
}

impl Phase {
    /// A quiet button and a link have no busy look in the design: while they
    /// work they look disabled.
    fn of(kind: ButtonKind, disabled: bool, busy: bool) -> Self {
        match (disabled, busy) {
            (false, false) => Self::Ready,
            (false, true) if kind.can_spin() => Self::Busy,
            _ => Self::Disabled,
        }
    }
}

/// The box of a button in one of its states, with the hover and the pressed
/// look, and without its content.
fn face(
    id: ElementId,
    kind: ButtonKind,
    size: ButtonSize,
    phase: Phase,
    t: &Theme,
) -> Stateful<Div> {
    let button = div()
        .id(id)
        .group(BUTTON)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(size.height()))
        .rounded(px(R_MD))
        .whitespace_nowrap()
        .text(size.text(kind))
        .when(kind != ButtonKind::Link, |b| b.px(px(size.side())));
    match kind {
        ButtonKind::Primary => filled(
            button,
            phase,
            [t.accent, t.accent_hover, t.accent_pressed],
            t.text_on_accent,
            t,
        ),
        ButtonKind::Danger => filled(
            button,
            phase,
            [t.danger_fill, t.danger_fill_hover, t.danger_fill_pressed],
            t.text_on_danger,
            t,
        ),
        ButtonKind::Secondary => {
            let (hover, pressed, strong) = (t.fill_hover, t.fill_pressed, t.border_strong);
            let button = button.border(px(BORDER));
            match phase {
                Phase::Disabled => unfilled(button, t),
                Phase::Busy => button
                    .border_color(t.border_control)
                    .text_color(t.text_primary),
                Phase::Ready => button
                    .border_color(t.border_control)
                    .text_color(t.text_primary)
                    .hover(move |s| s.bg(hover).border_color(strong))
                    .active(move |s| s.bg(pressed).border_color(strong)),
            }
        }
        ButtonKind::Quiet => {
            let (hover, pressed) = (t.fill_hover, t.fill_pressed);
            match phase {
                Phase::Disabled | Phase::Busy => button.text_color(t.text_disabled),
                Phase::Ready => button
                    .text_color(t.text_secondary)
                    .hover(move |s| s.bg(hover))
                    .active(move |s| s.bg(pressed)),
            }
        }
        ButtonKind::Link => match phase {
            Phase::Disabled | Phase::Busy => button.text_color(t.text_disabled),
            Phase::Ready => button
                .text_color(t.accent_text)
                .cursor(CursorStyle::PointingHand),
        },
    }
}

/// A button with a fill for each state. Disabled, it has none.
fn filled(
    button: Stateful<Div>,
    phase: Phase,
    [rest, hover, pressed]: [Hsla; 3],
    label: Hsla,
    t: &Theme,
) -> Stateful<Div> {
    let button = button.border(px(BORDER));
    match phase {
        Phase::Disabled => unfilled(button, t),
        Phase::Busy => button.bg(pressed).border_color(pressed).text_color(label),
        Phase::Ready => button
            .bg(rest)
            .border_color(rest)
            .text_color(label)
            .hover(move |s| s.bg(hover).border_color(hover))
            .active(move |s| s.bg(pressed).border_color(pressed)),
    }
}

/// Every disabled button with an edge looks the same.
fn unfilled(button: Stateful<Div>, t: &Theme) -> Stateful<Div> {
    button
        .border_color(t.border_hairline)
        .text_color(t.text_disabled)
}

/// A text that looks different while the pointer is on the element of `group`.
///
/// gpui gives a text its colour and its underline before it knows where the
/// pointer is: in a `hover` style they do nothing. So both looks are here, one
/// over the other, and one of them is seen.
pub(crate) fn hover_label(
    group: &'static str,
    label: SharedString,
    look: impl FnOnce(Div) -> Div,
) -> Div {
    let rest = div().group_hover(group, |s| s.invisible());
    let over = div()
        .absolute()
        .inset_0()
        .invisible()
        .group_hover(group, |s| s.visible());
    div()
        .relative()
        .child(rest.child(label.clone()))
        .child(look(over).child(label))
}

/// A button with a word on it.
#[derive(IntoElement)]
pub(crate) struct Button {
    id: ElementId,
    label: SharedString,
    kind: ButtonKind,
    size: ButtonSize,
    icon: Option<&'static str>,
    min_width: f32,
    disabled: bool,
    /// `None` for one that never is.
    busy: Option<bool>,
    tab_stop: bool,
    focus: Option<FocusHandle>,
    tooltip: Option<SharedString>,
    on_press: Option<ClickHandler>,
}

impl Button {
    /// A secondary button of the default size.
    pub(crate) fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind: ButtonKind::Secondary,
            size: ButtonSize::Default,
            icon: None,
            min_width: 0.,
            disabled: false,
            busy: None,
            tab_stop: true,
            focus: None,
            tooltip: None,
            on_press: None,
        }
    }

    pub(crate) fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }

    pub(crate) fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// A 16 px icon before the label.
    #[allow(dead_code)] // Drawn as §5.6 has it. No window has such a button yet.
    pub(crate) fn icon(mut self, name: &'static str) -> Self {
        self.icon = Some(name);
        self
    }

    pub(crate) fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Working on the last press: a spinner before the label, no clicks, and
    /// the same width as before. Quiet buttons and links look disabled.
    ///
    /// A button that can be busy says so also while it is not: a small one is
    /// a little wider from the beginning, with room for the spinner.
    pub(crate) fn busy(mut self, busy: bool) -> Self {
        self.busy = Some(busy);
        self
    }

    /// Whether Tab stops at it. Off for a button in one of many rows, whose
    /// key the list has.
    pub(crate) fn tab_stop(mut self, stop: bool) -> Self {
        self.tab_stop = stop;
        self
    }

    /// Uses the caller's focus handle, for a button that is given the focus.
    pub(crate) fn focus_handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    #[allow(dead_code)] // For a button that says why it is off. No window has one yet.
    pub(crate) fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    /// Runs on a click, and on Space or Return while it has the focus.
    pub(crate) fn on_press(
        mut self,
        press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_press = Some(Box::new(press));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = Theme::of(cx);
        let (kind, size) = (self.kind, self.size);
        let phase = Phase::of(kind, self.disabled, self.busy == Some(true));
        let enabled = phase != Phase::Disabled;
        let focus = control_focus(&self.id, self.focus, enabled && self.tab_stop, window, cx);
        // An icon has the colour of the label. A quiet button's label
        // changes under the pointer, and its icon follows.
        let ink = match (phase, kind) {
            (Phase::Disabled, _) => t.text_disabled,
            (_, ButtonKind::Primary) => t.text_on_accent,
            (_, ButtonKind::Danger) => t.text_on_danger,
            (_, ButtonKind::Secondary) => t.text_primary,
            (_, ButtonKind::Quiet) => t.text_secondary,
            (_, ButtonKind::Link) => t.accent_text,
        };
        let spinner_ink = if kind == ButtonKind::Secondary {
            t.text_secondary
        } else {
            ink
        };
        let (radius, border) = match kind {
            ButtonKind::Link => (0., 0.),
            ButtonKind::Quiet => (R_MD, 0.),
            _ => (R_MD, BORDER),
        };

        let row = |gap| div().flex().flex_none().items_center().gap(px(gap));
        let busy = phase == Phase::Busy;
        // What gives the button its width. While it works, this keeps its
        // room and is not drawn.
        let content = row(SP_6)
            .when(busy, |content| content.invisible())
            .children(self.icon.map(|name| {
                let hover = t.text_primary;
                icon(name, ink).when(phase == Phase::Ready && kind == ButtonKind::Quiet, |icon| {
                    icon.group_hover(BUTTON, move |s| s.text_color(hover))
                })
            }))
            .child(match kind {
                ButtonKind::Quiet if phase == Phase::Ready => {
                    hover_label(BUTTON, self.label.clone(), |l| l.text_color(t.text_primary))
                }
                ButtonKind::Link if phase == Phase::Ready => {
                    hover_label(BUTTON, self.label.clone(), |l| l.underline())
                }
                _ => div().child(self.label.clone()),
            });
        // An icon gives its place to the spinner.
        let needs_room = self.busy.is_some() && self.icon.is_none() && kind.can_spin();
        let working = busy.then(|| {
            // Over the whole box: the spinner takes from the side padding.
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    row(size.busy_gap())
                        .debug_selector(|| "spinner and label".into())
                        .child(spinner("busy", spinner_ink))
                        .child(self.label),
                )
        });

        let button = face(self.id, kind, size, phase, &t);
        let press = self.on_press.filter(|_| phase == Phase::Ready);
        on_press(button, is_press, press)
            .track_focus(&focus)
            .min_w(px(self.min_width))
            .when(needs_room, |b| b.px(px(size.busy_side())))
            .child(content)
            .children(working)
            .when_some(self.tooltip, |b, text| b.tip(text))
            .children(ring(&focus, Ring::Outside, radius, border, window, cx))
    }
}

/// A square button holding one 16 px icon. It always has a tooltip: the name
/// of its action and the shortcut.
#[derive(IntoElement)]
pub(crate) struct IconButton {
    id: ElementId,
    icon: &'static str,
    name: SharedString,
    size: f32,
    on: bool,
    disabled: bool,
    tab_stop: bool,
    focus: Option<FocusHandle>,
    on_press: Option<ClickHandler>,
}

impl IconButton {
    /// A button of the default size. `name` says what it does.
    pub(crate) fn new(id: impl Into<ElementId>, icon: &'static str, name: &str) -> Self {
        Self {
            id: id.into(),
            icon,
            name: tip_text(name, None),
            size: CONTROL_MD,
            on: false,
            disabled: false,
            tab_stop: true,
            focus: None,
            on_press: None,
        }
    }

    /// Adds the shortcut to the tooltip, in the system's own symbols.
    pub(crate) fn shortcut(mut self, shortcut: &str) -> Self {
        self.name = tip_text(&self.name, Some(shortcut));
        self
    }

    pub(crate) fn small(mut self) -> Self {
        self.size = CONTROL_SM;
        self
    }

    /// Toggled on.
    pub(crate) fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Whether Tab stops at it. Off for a button in one of many rows, whose
    /// key the list has.
    pub(crate) fn tab_stop(mut self, stop: bool) -> Self {
        self.tab_stop = stop;
        self
    }

    pub(crate) fn focus_handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

    /// Runs on a click, and on Space or Return while it has the focus.
    pub(crate) fn on_press(
        mut self,
        press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_press = Some(Box::new(press));
        self
    }
}

impl RenderOnce for IconButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = Theme::of(cx);
        let enabled = !self.disabled;
        let focus = control_focus(&self.id, self.focus, enabled && self.tab_stop, window, cx);
        let button = icon_face(self.id, self.icon, self.size, enabled, self.on, &t);
        on_press(button, is_press, self.on_press.filter(|_| enabled))
            .track_focus(&focus)
            .tip(self.name)
            .children(ring(&focus, Ring::Outside, R_MD, 0., window, cx))
    }
}

fn icon_face(
    id: ElementId,
    icon_name: &str,
    size: f32,
    enabled: bool,
    on: bool,
    t: &Theme,
) -> Stateful<Div> {
    let (hover, pressed, primary) = (t.fill_hover, t.fill_pressed, t.text_primary);
    let button = div()
        .id(id)
        .group(ICON_BUTTON)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(R_MD));
    if !enabled {
        return button.child(icon(icon_name, t.text_disabled));
    }
    if on {
        return button.bg(pressed).child(icon(icon_name, t.accent_text));
    }
    button
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(
            icon(icon_name, t.text_secondary)
                .group_hover(ICON_BUTTON, move |s| s.text_color(primary)),
        )
}

/// The box of the one primary button of a region. Disabled, it has no fill.
pub(crate) fn primary_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    t: &Theme,
) -> Stateful<Div> {
    let phase = if enabled {
        Phase::Ready
    } else {
        Phase::Disabled
    };
    face(id.into(), ButtonKind::Primary, ButtonSize::Large, phase, t)
        .min_w(px(BUTTON_PRIMARY_MIN_W))
        .child(label.into())
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Render, TestAppContext};

    use super::*;
    use crate::ui::keyboard_root;

    /// Three icon buttons in a row.
    struct Row {
        root: FocusHandle,
        buttons: [FocusHandle; 3],
        /// Whether Tab stops at the second one.
        middle: bool,
    }

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let buttons = self.buttons.iter().enumerate().map(|(ix, focus)| {
                IconButton::new(("button", ix), "close", "Close")
                    .focus_handle(focus)
                    .tab_stop(ix != 1 || self.middle)
            });
            keyboard_root(div().size_full(), &self.root).children(buttons)
        }
    }

    #[gpui::test]
    fn tab_passes_an_icon_button_that_is_no_stop(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::dark()));
        let (row, cx) = cx.add_window_view(|window, cx| {
            let root = cx.focus_handle();
            window.focus(&root);
            Row {
                root,
                buttons: [(); 3].map(|()| cx.focus_handle()),
                middle: false,
            }
        });
        let mut tab = |middle: bool| {
            row.update(cx, |row, cx| {
                row.middle = middle;
                cx.notify();
            });
            cx.run_until_parked();
            cx.simulate_keystrokes("tab");
            cx.update(|window, cx| {
                let buttons = &row.read(cx).buttons;
                buttons.iter().position(|focus| focus.is_focused(window))
            })
        };
        assert_eq!(tab(false), Some(0));
        assert_eq!(tab(false), Some(2));
        assert_eq!(tab(false), Some(0));
        // gpui keeps this with the handle, for all its clones, so it has to
        // be told again when it is a stop once more.
        assert_eq!(tab(true), Some(1));
        assert_eq!(tab(false), Some(2));
    }

    #[test]
    fn only_a_button_with_a_box_shows_that_it_works() {
        use ButtonKind::*;
        for kind in [Primary, Secondary, Danger] {
            assert_eq!(Phase::of(kind, false, true), Phase::Busy);
        }
        for kind in [Quiet, Link] {
            assert_eq!(Phase::of(kind, false, true), Phase::Disabled);
        }
        for kind in [Primary, Secondary, Quiet, Danger, Link] {
            assert_eq!(Phase::of(kind, false, false), Phase::Ready);
            assert_eq!(Phase::of(kind, true, true), Phase::Disabled);
        }
    }

    /// A button with another one to its right.
    struct Pair {
        kind: ButtonKind,
        size: ButtonSize,
        label: &'static str,
        icon: Option<&'static str>,
        min_width: f32,
        busy: bool,
    }

    impl Render for Pair {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let button = Button::new("button", self.label)
                .kind(self.kind)
                .size(self.size)
                .min_width(self.min_width)
                .busy(self.busy);
            let button = match self.icon {
                Some(icon) => button.icon(icon),
                None => button,
            };
            div()
                .flex()
                .child(div().debug_selector(|| "button".into()).child(button))
                .child(
                    div()
                        .debug_selector(|| "next".into())
                        .child(Button::new("next", "Next")),
                )
        }
    }

    #[gpui::test]
    fn a_busy_button_keeps_its_width_and_has_room_at_its_sides(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_global(Theme::dark()));
        let (pair, cx) = cx.add_window_view(|_, _| Pair {
            kind: ButtonKind::Primary,
            size: ButtonSize::Small,
            label: "",
            icon: None,
            min_width: 0.,
            busy: false,
        });
        use {ButtonKind::*, ButtonSize::*};
        for kind in [Primary, Secondary, Danger] {
            for size in [Small, Default, Large] {
                for label in ["OK", "Choose…", "Make room and go on"] {
                    for (icon, min_width) in [(None, 0.), (None, 80.), (Some("folder"), 0.)] {
                        let what = format!("{kind:?} {size:?} {label} {icon:?} {min_width}");
                        let mut boxes = |busy: bool| {
                            pair.update(cx, |pair, cx| {
                                *pair = Pair {
                                    kind,
                                    size,
                                    label,
                                    icon,
                                    min_width,
                                    busy,
                                };
                                cx.notify();
                            });
                            cx.run_until_parked();
                            ["button", "next"].map(|name| cx.debug_bounds(name).unwrap())
                        };
                        let rest = boxes(false);
                        assert_eq!(boxes(true), rest, "{what}");
                        let [button, _] = rest;
                        let content = cx.debug_bounds("spinner and label").unwrap();
                        let room = [
                            content.left() - button.left(),
                            button.right() - content.right(),
                        ];
                        // Inside the border, on both sides.
                        let least = px(BORDER + 6.);
                        assert!(room.iter().all(|side| *side >= least), "{what}: {room:?}");
                        assert!(
                            content.top() >= button.top() && content.bottom() <= button.bottom()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn only_a_button_that_can_be_busy_is_wider() {
        assert_eq!(ButtonSize::Small.busy_side(), 14.);
        assert_eq!(ButtonSize::Default.busy_side(), 15.);
        // A large one has the room as it is.
        assert_eq!(ButtonSize::Large.busy_side(), ButtonSize::Large.side());
    }
}
