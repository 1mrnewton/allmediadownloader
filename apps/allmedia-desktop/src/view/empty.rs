//! What the list area shows when it has no rows.

use gpui::{
    Div, Font, FontFeatures, FontStyle, SharedString, StyledText, TextRun, Window, div, prelude::*,
    px, relative,
};

use super::{MainView, model::Area, words};
use crate::{
    format,
    theme::{
        self, COL_PROGRESS_W, EMPTY_FROM_TOP, EMPTY_TEXT_W, SP_8, SP_32, TEXT_LG, TEXT_MD, TEXT_SM,
        TextExt, Theme,
    },
    ui,
};

impl MainView {
    /// The list area without rows. `None` leaves the bare sheet, which is
    /// all there is to show before the list has arrived.
    pub(super) fn render_no_rows(&self, area: Area, window: &Window, t: &Theme) -> Option<Div> {
        // Space above and below in the ratio that puts the content's
        // centre a little above the middle.
        let space = |part: f32| div().flex_grow().flex_shrink().flex_basis(relative(part));
        let frame = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .overflow_hidden()
            .child(space(EMPTY_FROM_TOP));
        let frame = match area {
            Area::Rows | Area::Blank => return None,
            // One line and nothing else.
            Area::EmptyFilter(text) => frame.child(
                div()
                    .flex_none()
                    .text(TEXT_MD)
                    .text_color(t.text_tertiary)
                    .child(text),
            ),
            Area::Unreadable => frame.child(unreadable(t)),
            Area::NoDownloads => self.no_downloads(frame, window, t),
        };
        Some(frame.child(space(1. - EMPTY_FROM_TOP)))
    }

    /// The mark at the size of a row bar, a heading and two lines. It does
    /// not move and has no colour.
    fn no_downloads(&self, frame: Div, window: &Window, t: &Theme) -> Div {
        // A folder the line has no room for is shortened in the string,
        // not wrapped and not cut at the edge.
        let (mut text, mut runs) = self.saved_to(&self.folder_name, t);
        let width = window
            .text_system()
            .shape_line(text.clone(), px(TEXT_SM.size), &runs, None)
            .width;
        if width > px(EMPTY_TEXT_W) {
            (text, runs) = self.saved_to(&format::middle(&self.folder_name), t);
        }
        frame
            .child(
                div()
                    .flex_none()
                    .w(px(COL_PROGRESS_W))
                    .child(ui::mark_bar(t)),
            )
            .child(heading("No downloads yet", t).mt(px(SP_32)))
            .child(line(t).child(NO_DOWNLOADS))
            .child(
                line(t)
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .child(StyledText::new(text).with_runs(runs)),
            )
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

/// What stands where the list would be when the core can't give it: what
/// happened, and under it what to do.
fn unreadable(t: &Theme) -> Div {
    let (what, then) = words::LIST_UNREADABLE;
    div()
        .flex()
        .flex_none()
        .flex_col()
        .items_center()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(SP_8))
                .child(ui::icon("failed", t.state_failed))
                .child(heading(what, t)),
        )
        .child(line(t).child(then))
}

fn heading(text: &'static str, t: &Theme) -> Div {
    div()
        .flex_none()
        .text(TEXT_LG)
        .text_color(t.text_primary)
        .child(text)
}

/// A line under a heading.
fn line(t: &Theme) -> Div {
    div()
        .flex_none()
        .mt(px(SP_8))
        .max_w(px(EMPTY_TEXT_W))
        .text(TEXT_MD)
        .text_color(t.text_secondary)
        .text_center()
}

const NO_DOWNLOADS: &str =
    "Paste a link in the field above, or drop a torrent file on this window.";

/// The words before and after the folder files are saved to.
const SAVED_TO: (&str, &str) = ("Files are saved to ", ".");
