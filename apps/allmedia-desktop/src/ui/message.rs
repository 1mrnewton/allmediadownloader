//! The sheet message (§5.10.3): what is wrong while a sheet is open, at the
//! top of its body.

use gpui::{Div, SharedString, div, prelude::*, px};

use super::{icon, tooltip::cut_text};
use crate::theme::{FeaturesExt, R_MD, SP_8, SP_12, TEXT_MD, TextExt, Theme, features_name};

/// The rest of a longer text is in its tooltip.
const LINES: usize = 2;

/// A sentence that says what is wrong: a danger, or else a warning. The room
/// under it is the caller's.
pub(crate) fn message(danger: bool, text: impl Into<SharedString>, t: &Theme) -> Div {
    let (sign, ground, ink) = if danger {
        ("failed", t.danger_subtle, t.state_failed)
    } else {
        ("warning", t.warning_subtle, t.state_warning)
    };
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
        .items_start()
        .gap(px(SP_8))
        .px(px(SP_12))
        .py(px(SP_8))
        .rounded(px(R_MD))
        .bg(ground)
        .text(TEXT_MD)
        .features(features_name())
        .text_color(t.text_primary)
        .child(sign)
        .child(cut_text("message", text, LINES).flex_1())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hyphen_in_a_message_is_no_wider_than_a_hyphen() {
        for danger in [true, false] {
            let mut message = message(danger, "This video is DRM-protected.", &Theme::dark());
            let style = message.text_style().clone().expect("a text style");
            assert_eq!(style.font_features, Some(features_name()));
        }
    }
}
