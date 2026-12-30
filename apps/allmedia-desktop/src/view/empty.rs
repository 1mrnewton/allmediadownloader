//! What the list area shows when it has no rows.

use gpui::{Div, div, prelude::*, px, relative};

use super::{MainView, model::Area, words};
use crate::{
    paths,
    theme::{
        COL_PROGRESS_W, EMPTY_FROM_TOP, EMPTY_TEXT_W, SP_8, SP_16, SP_32, TEXT_LG, TEXT_MD,
        TEXT_SM, TextExt, Theme,
    },
    ui::{self, path_sentence},
};

impl MainView {
    /// The list area without rows. `None` leaves the bare sheet, which is
    /// all there is to show before the list has arrived.
    pub(super) fn render_no_rows(&self, area: Area, t: &Theme) -> Option<Div> {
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
            Area::NoDownloads => self.no_downloads(frame, t),
        };
        Some(frame.child(space(1. - EMPTY_FROM_TOP)))
    }

    /// The mark at the size of a row bar, a heading and two lines. It does
    /// not move and has no colour.
    fn no_downloads(&self, frame: Div, t: &Theme) -> Div {
        let (before, after) = self.saved_to();
        let folder = paths::shown(&self.folder);
        let said = format!("{before}{folder}{after}");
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
                    // It is one line, and the path in it is cut before that
                    // is wrapped: it may be as wide as the list.
                    .max_w_full()
                    .px(px(SP_16))
                    .text(TEXT_SM)
                    .text_color(t.text_tertiary)
                    .debug_selector(move || said)
                    // The line shortens the path if it has no room for it.
                    .child(path_sentence("files go to", before, folder, &[after])),
            )
    }

    /// What is true of where new files go, before and after the name of the
    /// download folder.
    fn saved_to(&self) -> (&'static str, &'static str) {
        let mut folders = self.settings.categories.iter();
        let elsewhere = folders.clone().any(|category| {
            let folder = self.folder_of_category(category);
            !folder.starts_with(&self.folder)
        });
        let sorts = folders.any(|category| self.folder_of_category(category) != self.folder);
        let after = match (sorts, elsewhere) {
            (false, _) => ".",
            (true, false) => ", sorted by category.",
            (true, true) => ", or where their category says.",
        };
        ("Files are saved to ", after)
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
