//! Buttons (§5.7).
//!
//! [`Button`] and [`IconButton`] are whole controls: they take the focus,
//! show the ring, answer Space and Return and carry a tooltip. The three
//! functions at the end give the bare box of a button to a caller that adds
//! its own `on_click`; they are not tab stops.

use gpui::{
    App, ClickEvent, CursorStyle, Div, ElementId, FocusHandle, Hsla, IntoElement, SharedString,
    Stateful, Window, div, prelude::*, px,
};

use super::{
    focus::{ClickHandler, control_focus, is_press, on_press, ring},
    icon, spinner,
    tooltip::{TooltipExt, tip_text},
};
use crate::theme::{
    BORDER, BUTTON_PRIMARY_MIN_W, CONTROL_LG, CONTROL_MD, CONTROL_SM, ICON, MARK, R_MD, Ring, SP_6,
    SP_8, SP_12, SP_16, TEXT_MD_HEAVY, TEXT_MD_STRONG, TEXT_SM_STRONG, TextExt, TextToken, Theme,
};

/// The hover group of an icon button, so its glyph can follow the hover.
const ICON_BUTTON: &str = "icon-button";
/// The same for the icon of a button with a label.
const BUTTON: &str = "button";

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
            let (hover, pressed, primary) = (t.fill_hover, t.fill_pressed, t.text_primary);
            match phase {
                Phase::Disabled => button.text_color(t.text_disabled),
                Phase::Busy => button.text_color(t.text_secondary),
                Phase::Ready => button
                    .text_color(t.text_secondary)
                    .hover(move |s| s.bg(hover).text_color(primary))
                    .active(move |s| s.bg(pressed).text_color(primary)),
            }
        }
        ButtonKind::Link => match phase {
            Phase::Disabled => button.text_color(t.text_disabled),
            Phase::Busy => button.text_color(t.accent_text),
            Phase::Ready => button
                .text_color(t.accent_text)
                .cursor(CursorStyle::PointingHand)
                .hover(|s| s.underline()),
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
    busy: bool,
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
            busy: false,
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
    /// the same width as before.
    pub(crate) fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    /// Uses the caller's focus handle, for a button that is given the focus.
    pub(crate) fn focus_handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }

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
        let phase = match (self.disabled, self.busy) {
            (true, _) => Phase::Disabled,
            (false, true) => Phase::Busy,
            (false, false) => Phase::Ready,
        };
        let focus = control_focus(&self.id, self.focus, !self.disabled, window, cx);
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

        let content = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(SP_6))
            .map(|content| match (phase, self.icon) {
                // The spinner and its gap are taken from the side padding,
                // half on each side, so the button keeps its width.
                (Phase::Busy, None) => content
                    .mx(px(-(MARK + SP_6) / 2.))
                    .child(spinner("busy", spinner_ink)),
                // It takes the place of the icon, in a box of the same size.
                (Phase::Busy, Some(_)) => content.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(ICON))
                        .child(spinner("busy", spinner_ink)),
                ),
                (_, Some(name)) => {
                    let hover = t.text_primary;
                    content.child(
                        icon(name, ink)
                            .when(phase == Phase::Ready && kind == ButtonKind::Quiet, |icon| {
                                icon.group_hover(BUTTON, move |s| s.text_color(hover))
                            }),
                    )
                }
                (_, None) => content,
            })
            .child(self.label);

        face(self.id, kind, size, phase, &t)
            .track_focus(&focus)
            .min_w(px(self.min_width))
            .child(content)
            .when_some(self.tooltip, |b, text| b.tip(text))
            .when_some(
                self.on_press.filter(|_| phase == Phase::Ready),
                |b, press| on_press(b, is_press, press),
            )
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
        let focus = control_focus(&self.id, self.focus, enabled, window, cx);
        icon_face(self.id, self.icon, self.size, enabled, self.on, &t)
            .track_focus(&focus)
            .tip(self.name)
            .when_some(self.on_press.filter(|_| enabled), |b, press| {
                on_press(b, is_press, press)
            })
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

/// The box of a small secondary button with a word on it.
pub(crate) fn small_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    t: &Theme,
) -> Stateful<Div> {
    face(
        id.into(),
        ButtonKind::Secondary,
        ButtonSize::Small,
        Phase::Ready,
        t,
    )
    .child(label.into())
}

/// The box of a square button holding one 16 px icon. `size` is a control
/// height.
pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    size: f32,
    enabled: bool,
    t: &Theme,
) -> Stateful<Div> {
    icon_face(id.into(), icon_name, size, enabled, false, t)
}
