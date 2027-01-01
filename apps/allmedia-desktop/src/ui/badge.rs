//! Badges and tags (§5.18): a count, a short fact in a box, a dot of colour.
//! None of them is used for the state of a download; the state line does that.

use gpui::{Div, Hsla, SharedString, div, prelude::*, px};

use crate::{
    format,
    theme::{
        BORDER, FeaturesExt, R_SM, SP_6, STATE_DOT, TAG_H, TEXT_SM, TEXT_XS, TextExt, Theme,
        features_name,
    },
};

/// What a tag says about the thing it stands beside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TagKind {
    /// A plain fact: "HDR", "60 fps".
    #[allow(dead_code)] // Drawn as §5.18 has it. No window has such a tag yet.
    Neutral,
    /// The one that is chosen for you: "Default".
    #[allow(dead_code)] // As above.
    Accent,
    /// It needs something first: "Needs ffmpeg".
    Warning,
    /// It cannot be had: "DRM-protected".
    Danger,
}

/// A short fact, on one line.
pub(crate) fn tag(kind: TagKind, text: impl Into<SharedString>, t: &Theme) -> Div {
    let tag = div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(TAG_H))
        .px(px(SP_6))
        .rounded(px(R_SM))
        .text(TEXT_XS)
        // For the hyphen of "DRM-protected" (§3.2).
        .features(features_name())
        .whitespace_nowrap()
        .child(text.into());
    match kind {
        TagKind::Neutral => tag
            .border(px(BORDER))
            .border_color(t.border_control)
            .text_color(t.text_secondary),
        TagKind::Accent => tag.bg(t.info_subtle).text_color(t.accent_text),
        TagKind::Warning => tag.bg(t.warning_subtle).text_color(t.state_warning),
        TagKind::Danger => tag.bg(t.danger_subtle).text_color(t.state_failed),
    }
}

/// A plain number. The place it stands in gives its colour; zero is hidden.
pub(crate) fn count(n: usize, color: Hsla) -> Option<Div> {
    (n > 0).then(|| {
        div()
            .flex_none()
            .text(TEXT_SM)
            .text_color(color)
            .child(format::count(n))
    })
}

/// A dot in a state colour, where a 12 px mark does not fit.
pub(crate) fn state_dot(color: Hsla) -> Div {
    div()
        .flex_none()
        .size(px(STATE_DOT))
        .rounded_full()
        .bg(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hyphen_in_a_tag_is_no_wider_than_a_hyphen() {
        let t = Theme::dark();
        for kind in [TagKind::Warning, TagKind::Danger] {
            let mut tag = tag(kind, "DRM-protected", &t);
            let style = tag.text_style().clone().expect("a text style");
            assert_eq!(style.font_features, Some(features_name()), "{kind:?}");
        }
    }
}
