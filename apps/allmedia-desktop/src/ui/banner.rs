//! The banner (§5.14): one lasting problem or offer of the whole app, across
//! the main column under the toolbar.

use gpui::{
    App, ClickEvent, ElementId, Hsla, IntoElement, SharedString, Window, div, prelude::*, px,
};

use super::{
    button::{Button, ButtonSize, IconButton},
    focus::ClickHandler,
    icon,
    tooltip::cut_text,
};
use crate::theme::{BANNER_H, BORDER, SP_8, SP_16, TEXT_MD, TextExt, Theme};

/// What a banner is about. Of several, the first in this order shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BannerKind {
    Error,
    #[allow(dead_code)] // For the format sheet's hints: ffmpeg is missing.
    Warning,
    #[allow(dead_code)] // For the format sheet: rows that wait for a choice.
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

    /// The ground and the colour of the icon.
    fn colors(self, t: &Theme) -> (Hsla, Hsla) {
        match self {
            Self::Error => (t.danger_subtle, t.state_failed),
            Self::Warning => (t.warning_subtle, t.state_warning),
            Self::Info => (t.info_subtle, t.accent_text),
        }
    }
}

#[derive(IntoElement)]
pub(crate) struct Banner {
    id: ElementId,
    kind: BannerKind,
    text: SharedString,
    buttons: Vec<Button>,
    on_close: Option<ClickHandler>,
}

impl Banner {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        kind: BannerKind,
        text: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            text: text.into(),
            buttons: Vec::new(),
            on_close: None,
        }
    }

    /// Adds a button, drawn small. A banner has two at most.
    #[allow(dead_code)] // For the settings: "Choose folder…".
    pub(crate) fn button(mut self, button: Button) -> Self {
        self.buttons.push(button.size(ButtonSize::Small));
        self
    }

    /// Makes it one that can be closed.
    #[allow(dead_code)] // For the settings: the copied link.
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
                cut_text("text", self.text, 1)
                    .flex_1()
                    .text(TEXT_MD)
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
