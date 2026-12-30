//! Torrent files of the user: dropped on the window (§5.15), or picked with
//! "Open torrent file…" (§5.21). The core reads each of them once, off this
//! thread, and never looks for it again.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{
    App, Context, DispatchPhase, Div, DragMoveEvent, ExternalPaths, FileDropEvent,
    PathPromptOptions, Task, canvas, div, prelude::*, px,
};

use super::MainView;
use crate::{
    instance::{add_files, is_torrent_file},
    theme::{MARKER, R_LG, SP_4, SP_8, TEXT_LG, TextExt, Theme},
};

/// Asks the user for torrent files. None when they choose nothing.
pub(super) type PickFiles = Rc<dyn Fn(&mut App) -> Task<Vec<PathBuf>>>;

/// The system's own picker. It can't be told to show torrent files only.
pub(super) fn system_picker() -> PickFiles {
    Rc::new(|cx| {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |_| match picked.await {
            Ok(Ok(Some(files))) => files,
            _ => Vec::new(),
        })
    })
}

fn has_torrent<'a>(files: impl IntoIterator<Item = &'a PathBuf>) -> bool {
    files
        .into_iter()
        .any(|file| is_torrent_file(file.as_path()))
}

impl MainView {
    /// Has the window take files from outside, wherever they are let go.
    pub(super) fn takes_files(root: Div, cx: &mut Context<Self>) -> Div {
        root.on_drag_move(
            cx.listener(|this, drag: &DragMoveEvent<ExternalPaths>, _, cx| {
                let shows = has_torrent(drag.drag(cx).paths());
                this.show_drop_target(shows, cx);
            }),
        )
        .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
            this.files_dropped(files.paths().to_vec(), cx);
        }))
        .child(leaves(cx))
    }

    pub(super) fn show_drop_target(&mut self, shows: bool, cx: &mut Context<Self>) {
        if self.is_drop_target != shows {
            self.is_drop_target = shows;
            cx.notify();
        }
    }

    pub(super) fn files_dropped(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.show_drop_target(false, cx);
        self.add_files(files, cx);
    }

    /// Asks for torrent files. While the picker is open there is no second
    /// one.
    pub(super) fn open_torrent_files(&mut self, cx: &mut Context<Self>) {
        if self.picking_files.is_some() {
            return;
        }
        let picked = (self.pick_files.clone())(cx);
        self.picking_files = Some(cx.spawn(async move |this, cx| {
            let files = picked.await;
            let _ = this.update(cx, |this, cx| {
                this.picking_files = None;
                this.add_files(files, cx);
            });
        }));
    }

    /// Each file is a download of its own. They are asked about together, as
    /// links are that were added in one go.
    fn add_files(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        if files.is_empty() {
            return;
        }
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let refused = add_files(&core, files).await;
            let _ = this.update(cx, |this, cx| {
                this.show_added(refused.as_ref(), cx);
                if let Some(refused) = refused {
                    this.tell_of_refused(&refused, cx);
                }
            });
        })
        .detach();
    }

    /// Where files can be let go, over the list.
    pub(super) fn render_drop_target(&self, t: &Theme) -> Option<Div> {
        let words = div()
            .px(px(SP_8))
            .py(px(SP_4))
            .bg(t.bg_sheet)
            .text(TEXT_LG)
            .text_color(t.text_primary)
            .child("Drop to add");
        let target = div()
            .debug_selector(|| "drop target".into())
            .absolute()
            .inset(px(SP_8))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(R_LG))
            .border(px(MARKER))
            .border_dashed()
            .border_color(t.accent)
            .child(words);
        self.is_drop_target.then_some(target)
    }
}

/// Hears that what was dragged has left the window. Nothing moves in it then,
/// and no element is told.
fn leaves(cx: &mut Context<MainView>) -> impl IntoElement {
    let main = cx.weak_entity();
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            window.on_mouse_event(move |event: &FileDropEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && matches!(event, FileDropEvent::Exited) {
                    let _ = main.update(cx, |this, cx| this.show_drop_target(false, cx));
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// The name of a file or a folder of a download, as it may be shown.
pub(super) fn name_of(file: &Path) -> String {
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    crate::torrents::shown(&name).to_string()
}
