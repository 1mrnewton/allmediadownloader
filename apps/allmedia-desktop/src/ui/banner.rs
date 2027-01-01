//! The banner (§5.14): one lasting problem or offer of the whole app, across
//! the main column under the toolbar.

use gpui::{
    App, ClickEvent, ElementId, FontFeatures, Hsla, IntoElement, SharedString, Window, div,
    prelude::*, px,
};

use super::{
    button::{Button, ButtonSize, IconButton},
    fitted::Fitted,
    focus::ClickHandler,
    icon,
    tooltip::cut_text,
};
use crate::theme::{
    BANNER_H, BORDER, FeaturesExt, SP_8, SP_16, TEXT_MD, TextExt, Theme, features_name, features_ui,
};

/// What a banner is about. Of several, the first in this order shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BannerKind {
    Error,
    Warning,
    Info,
}

impl BannerKind {
    fn icon(self) -> &'static str {
        match self {
            Self::Error => "failed",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }

    /// How its text is set (§3.2). An error names a folder, and an offer a link
    /// or a file. A warning has a figure that changes while it is read.
    fn features(self) -> FontFeatures {
        match self {
            Self::Error | Self::Info => features_name(),
            Self::Warning => features_ui(),
        }
    }

    /// The ground and the colour of the icon.
    fn colors(self, t: &Theme) -> (Hsla, Hsla) {
        match self {
            Self::Error => (t.danger_subtle, t.state_failed),
            Self::Warning => (t.warning_subtle, t.state_warning),
            Self::Info => (t.info_subtle, t.accent_text),
        }
    }
}

/// What it says, on one line.
enum Line {
    /// Cut at its end.
    Text(SharedString),
    /// It has a way of its own to be short.
    Fitted(Box<Fitted>),
}

#[derive(IntoElement)]
pub(crate) struct Banner {
    id: ElementId,
    kind: BannerKind,
    line: Line,
    buttons: Vec<Button>,
    on_close: Option<ClickHandler>,
}

impl Banner {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        kind: BannerKind,
        text: impl Into<SharedString>,
    ) -> Self {
        Self::with(id.into(), kind, Line::Text(text.into()))
    }

    /// One whose line shortens itself, as that with a path in it.
    pub(crate) fn fitted(id: impl Into<ElementId>, kind: BannerKind, line: Fitted) -> Self {
        Self::with(id.into(), kind, Line::Fitted(Box::new(line)))
    }

    fn with(id: ElementId, kind: BannerKind, line: Line) -> Self {
        Self {
            id,
            kind,
            line,
            buttons: Vec::new(),
            on_close: None,
        }
    }

    /// Adds a button, drawn small. A banner has two at most.
    pub(crate) fn button(mut self, button: Button) -> Self {
        self.buttons.push(button.size(ButtonSize::Small));
        self
    }

    /// Makes it one that can be closed.
    pub(crate) fn on_close(
        mut self,
        close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_close = Some(Box::new(close));
        self
    }
}

impl RenderOnce for Banner {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = Theme::of(cx);
        let (ground, ink) = self.kind.colors(&t);
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(SP_8))
            .w_full()
            .h(px(BANNER_H))
            .px(px(SP_16))
            .bg(ground)
            .border_b(px(BORDER))
            .border_color(t.border_hairline)
            .child(icon(self.kind.icon(), ink))
            .child(
                match self.line {
                    Line::Text(text) => cut_text("text", text, 1),
                    Line::Fitted(line) => div().id("line").min_w_0().child(*line),
                }
                .flex_1()
                .text(TEXT_MD)
                .features(self.kind.features())
                .text_color(t.text_primary),
            )
            .children(self.buttons)
            .children(self.on_close.map(|close| {
                IconButton::new("close", "close", "Close")
                    .small()
                    .on_press(close)
            }))
    }
}
