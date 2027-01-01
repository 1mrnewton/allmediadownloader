//! Torrent files of the user: dropped on the window (§5.15), or picked with
//! "Open torrent file…" (§5.21). The core reads each of them once, off this
//! thread, and never looks for it again.

use std::{
    fmt::Display,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{
    App, Context, DispatchPhase, Div, DragMoveEvent, ExternalPaths, FileDropEvent, MouseMoveEvent,
    MouseUpEvent, PathPromptOptions, Task, canvas, div, prelude::*, px,
};
use tracing::warn;

use super::MainView;
use crate::{
    instance::{add_files, is_torrent_file},
    theme::{MARKER, R_LG, SP_4, SP_8, TEXT_LG, TextExt, Theme},
};

const NO_PICKER: &str = "Couldn’t open the file picker.";

/// The files that the user has picked: none when they choose nothing. Or why
/// they could not be asked, for the log.
type Picked = Result<Vec<PathBuf>, String>;

/// Asks the user for torrent files.
pub(super) type PickFiles = Rc<dyn Fn(&mut App) -> Task<Picked>>;

/// The system's own picker. It can't be told to show torrent files only.
pub(super) fn system_picker() -> PickFiles {
    Rc::new(|cx| {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |_| answer(picked.await))
    })
}

/// What gpui's answer means. On Linux it can be that there is nothing that
/// would show a picker: the desktop portal is a package of its own.
fn answer(picked: Result<Result<Option<Vec<PathBuf>>, impl Display>, impl Display>) -> Picked {
    match picked {
        Ok(Ok(files)) => Ok(files.unwrap_or_default()),
        Ok(Err(e)) => Err(format!("{e:#}")),
        // It has gone without a word.
        Err(e) => Err(e.to_string()),
    }
}

fn has_torrent<'a>(files: impl IntoIterator<Item = &'a PathBuf>) -> bool {
    files
        .into_iter()
        .any(|file| is_torrent_file(file.as_path()))
}

impl MainView {
    /// Has the window take files from outside, wherever they are let go and
    /// whatever is open: a sheet can come up by itself while they are dragged.
    pub(super) fn takes_files(root: Div, cx: &mut Context<Self>) -> Div {
        root.on_drag_move(
            cx.listener(|this, drag: &DragMoveEvent<ExternalPaths>, _, cx| {
                let files = drag.drag(cx).paths();
                #[cfg(test)]
                let files = this.drags.as_deref().unwrap_or(files);
                if this.dragged != files {
                    this.dragged = files.to_vec();
                    cx.notify();
                }
            }),
        )
        .child(ends_of_drags(cx))
    }

    /// Files that the window can take are dragged over it.
    pub(super) fn is_drop_target(&self) -> bool {
        has_torrent(&self.dragged)
    }

    /// Asks for torrent files. While the picker is open there is no second
    /// one.
    pub(super) fn open_torrent_files(&mut self, cx: &mut Context<Self>) {
        if self.picking_files.is_some() {
            return;
        }
        let picked = (self.pick_files.clone())(cx);
        self.picking_files = Some(cx.spawn(async move |this, cx| {
            let picked = picked.await;
            let _ = this.update(cx, |this, cx| {
                this.picking_files = None;
                match picked {
                    Ok(files) => this.add_files(files, cx),
                    Err(e) => {
                        warn!("the file picker can't be opened: {e}");
                        this.complain(NO_PICKER, cx);
                    }
                }
            });
        }));
    }

    /// Each file is a download of its own. They are asked about together, as
    /// links are that were added in one go.
    pub(super) fn add_files(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        if files.is_empty() {
            return;
        }
        self.user_has_more(cx);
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
        self.is_drop_target().then_some(target)
    }
}

/// Hears how a drag of files ends, before any element does. They are let go,
/// which comes as the release of a mouse button and only to what is under the
/// pointer, a scrim for one; or they leave the window, and nothing moves in it
/// then. Should neither be told, the next move of the pointer has no drag.
fn ends_of_drags(cx: &mut Context<MainView>) -> impl IntoElement {
    let main = cx.weak_entity();
    let ends = move |are_dropped: bool, cx: &mut App| {
        let _ = main.update(cx, |this, cx| {
            if this.dragged.is_empty() {
                return;
            }
            let files = std::mem::take(&mut this.dragged);
            cx.notify();
            if are_dropped {
                this.add_files(files, cx);
            }
        });
    };
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            let is_first = |phase| phase == DispatchPhase::Capture;
            window.on_mouse_event({
                let ends = ends.clone();
                move |_: &MouseUpEvent, phase, _, cx| {
                    if is_first(phase) {
                        ends(cx.has_active_drag(), cx);
                    }
                }
            });
            window.on_mouse_event({
                let ends = ends.clone();
                move |event: &FileDropEvent, phase, _, cx| {
                    if is_first(phase) && matches!(event, FileDropEvent::Exited) {
                        ends(false, cx);
                    }
                }
            });
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, cx| {
                if is_first(phase) && !cx.has_active_drag() {
                    ends(false, cx);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picker_that_fails_is_not_one_where_nothing_was_picked() {
        type Answer = Result<Result<Option<Vec<PathBuf>>, &'static str>, &'static str>;
        let files = || vec![PathBuf::from("/a.torrent")];
        let picked: Answer = Ok(Ok(Some(files())));
        assert_eq!(answer(picked), Ok(files()));
        let cancelled: Answer = Ok(Ok(None));
        assert_eq!(answer(cancelled), Ok(Vec::new()));
        for failed in [Ok(Err("no portal")), Err("no portal")] as [Answer; 2] {
            assert_eq!(answer(failed), Err("no portal".to_owned()));
        }
    }
}
