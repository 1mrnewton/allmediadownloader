//! What the list area shows when it has no rows.

use gpui::{
    Div, Font, FontFeatures, FontStyle, SharedString, StyledText, TextRun, Window, div, prelude::*,
    px, relative,
};

use super::MainView;
use crate::{
    format,
    theme::{
        self, COL_PROGRESS_W, EMPTY_FROM_TOP, EMPTY_TEXT_W, SP_8, SP_32, TEXT_LG, TEXT_MD, TEXT_SM,
        TextExt, Theme,
    },
    ui,
};

impl MainView {
    pub(super) fn render_empty(&self, window: &Window, t: &Theme) -> Div {
        // Space above and below in the ratio that puts the content's
        // centre a little above the middle.
        let frame = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .overflow_hidden();
        let above = div()
            .flex_grow()
            .flex_shrink()
            .flex_basis(relative(EMPTY_FROM_TOP));
        let below = div()
            .flex_grow()
            .flex_shrink()
            .flex_basis(relative(1. - EMPTY_FROM_TOP));

        // An empty filter: one line and nothing else.
        if let Some(text) = self.filter.empty_text().filter(|_| !self.list.is_empty()) {
            return frame
                .child(above)
                .child(
                    div()
                        .flex_none()
                        .text(TEXT_MD)
                        .text_color(t.text_tertiary)
                        .child(text),
                )
                .child(below);
        }

        // Nothing at all: the mark at the size of a row bar, a heading and
        // two lines. It does not move and has no colour.
        // A folder the line has no room for is shortened in the string,
        // not wrapped and not cut at the edge.
        let (mut text, mut runs) = self.saved_to(&self.folder, t);
        let width = window
            .text_system()
            .shape_line(text.clone(), px(TEXT_SM.size), &runs, None)
            .width;
        if width > px(EMPTY_TEXT_W) {
            (text, runs) = self.saved_to(&format::middle(&self.folder), t);
        }
        frame
            .child(above)
            .child(
                div()
                    .flex_none()
                    .w(px(COL_PROGRESS_W))
                    .child(ui::mark_bar(t)),
            )
            .child(
                div()
                    .flex_none()
                    .mt(px(SP_32))
                    .text(TEXT_LG)
                    .text_color(t.text_primary)
                    .child("No downloads yet"),
            )
            .child(
                div()
                    .flex_none()
                    .mt(px(SP_8))
                    .max_w(px(EMPTY_TEXT_W))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .text_center()
                    .child("Paste a link in the field above."),
            )
            .child(
                div()
                    .flex_none()
                    .mt(px(SP_8))
                    .max_w(px(EMPTY_TEXT_W))
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .text_center()
                    .child(StyledText::new(text).with_runs(runs)),
            )
            .child(below)
    }

    /// Where files go, as one text in two feature sets: the sentence is
    /// interface text, and the folder in it is a machine string, set with
    /// the slashed zero like every path.
    fn saved_to(&self, folder: &str, t: &Theme) -> (SharedString, Vec<TextRun>) {
        let run = |text: &str, features: FontFeatures| TextRun {
            len: text.len(),
            font: Font {
                family: self.font.clone(),
                features,
                fallbacks: None,
                weight: TEXT_SM.weight,
                style: FontStyle::Normal,
            },
            color: t.text_tertiary,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = vec![
            run(SAVED_TO.0, theme::features_ui()),
            run(folder, theme::features_data()),
            run(SAVED_TO.1, theme::features_ui()),
        ];
        let text = format!("{}{folder}{}", SAVED_TO.0, SAVED_TO.1);
        (text.into(), runs)
    }
}

/// The words before and after the folder files are saved to.
const SAVED_TO: (&str, &str) = ("Files are saved to ", ".");
