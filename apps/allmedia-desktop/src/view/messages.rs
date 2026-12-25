//! What the window says and asks beside the rows (§5.12, §5.14): toasts for
//! an action that has no row to show how it went, a banner for a problem that
//! lasts, and a dialog before something is lost.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process,
    time::Duration,
};

use allmedia_core::{CoreError, JobId};
use gpui::{
    Context, DismissEvent, Div, Entity, SharedString, Subscription, Window, div, prelude::*,
};
use tracing::warn;

use super::{
    MainView, each, failures,
    keys::{TabPlace, TabPlaceExt},
    model::{Question, Row},
    words,
};
use crate::{
    instance::Refused,
    ui::{Banner, BannerKind, Button, Dialog, DialogEvent, DialogText, Toast, ToastKind},
};

/// The dialog that is open, and what listens to it.
pub(super) struct Asking {
    pub(super) dialog: Entity<Dialog>,
    _answers: [Subscription; 2],
}

impl MainView {
    /// Says that something worked.
    pub(super) fn say(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.show(ToastKind::Done, text.into(), cx);
    }

    /// Says that something did not work, until the message is closed.
    pub(super) fn complain(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.show(ToastKind::Error, text.into(), cx);
    }

    fn show(&mut self, kind: ToastKind, text: SharedString, cx: &mut Context<Self>) {
        self.toasts
            .update(cx, |toasts, cx| toasts.show(Toast::new(kind, text), cx));
    }

    /// An error of the core in the window's words. Its own text is for the
    /// log.
    pub(super) fn show_error(&mut self, error: &CoreError, cx: &mut Context<Self>) {
        warn!("{error}");
        self.complain(words::error_text(error), cx);
    }

    /// The core did not take some of the links the app was opened with, or
    /// another process has handed to it. Whoever asked it has written the
    /// log's line.
    pub(crate) fn opened_links_refused(&mut self, refused: &Refused, cx: &mut Context<Self>) {
        let Refused { why, texts, of } = refused;
        self.complain(words::opened_with(texts, *of, why), cx);
    }

    // ---- questions ----------------------------------------------------------

    /// Asks before something is lost. `then` runs when the answer is yes, and
    /// is told whether the checkbox was ticked.
    fn ask(
        &mut self,
        question: Question,
        then: impl Fn(&mut Self, bool, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = DialogText {
            title: question.title.into(),
            body: question.body.into(),
            action: question.action.into(),
        };
        let dialog = Dialog::open(text, true, window, cx);
        if let Some(option) = question.option {
            dialog.update(cx, |dialog, cx| dialog.set_option(option, false, cx));
        }
        let answers = [
            cx.subscribe(&dialog, move |this, _, answer: &DialogEvent, cx| {
                if let DialogEvent::Confirmed { option } = *answer {
                    then(this, option, cx);
                }
            }),
            cx.subscribe(&dialog, |this, gone, _: &DismissEvent, cx| {
                // Another one may have taken its place.
                if this.asking.as_ref().is_some_and(|open| open.dialog == gone) {
                    this.asking = None;
                    cx.notify();
                }
            }),
        ];
        self.asking = Some(Asking {
            dialog,
            _answers: answers,
        });
        cx.notify();
    }

    /// Takes these downloads off the list. It asks first when one of them has
    /// not finished.
    pub(super) fn ask_to_remove(
        &mut self,
        ids: &[JobId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.list.present(ids);
        match self.list.remove_question(&ids) {
            None => self.remove(&ids, false, cx),
            Some(question) => {
                let then = move |this: &mut Self, files, cx: &mut Context<Self>| {
                    this.remove(&ids, files, cx);
                };
                self.ask(question, then, window, cx);
            }
        }
    }

    /// Deletes the files of the finished ones of these downloads, after
    /// asking. They leave the list with them.
    pub(super) fn ask_to_delete(
        &mut self,
        ids: &[JobId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.list.with_file(ids);
        if !ids.is_empty() {
            let question = self.list.delete_question(&ids);
            let then =
                move |this: &mut Self, _, cx: &mut Context<Self>| this.remove(&ids, true, cx);
            self.ask(question, then, window, cx);
        }
    }

    /// `files`: the files of the finished ones go too.
    pub(super) fn remove(&mut self, ids: &[JobId], files: bool, cx: &mut Context<Self>) {
        let ids = self.list.present(ids);
        let with_file = if files {
            self.list.with_file(&ids)
        } else {
            Vec::new()
        };
        let (core, count) = (self.core.clone(), ids.len());
        cx.spawn(async move |this, cx| {
            let removed = each(ids, "removed", async |id| {
                core.remove(id, with_file.contains(&id)).await
            })
            .await;
            let _ = this.update(cx, |this, cx| match removed {
                // One row that goes is seen to go.
                Ok(()) if count > 1 => this.say(words::removed(count), cx),
                Ok(()) => {}
                Err(e) => this.show_error(&e, cx),
            });
        })
        .detach();
    }

    // ---- the banner ---------------------------------------------------------

    /// Looks into a failure that has just happened: when the folder can't be
    /// written to, the next download will fail as well, and the window says
    /// so until it is over.
    pub(super) fn note_failure(&mut self, id: JobId, cx: &mut Context<Self>) {
        let of_folder = self.list.get(id).is_some_and(|row: &Row| {
            let reason = row.failure_detail().unwrap_or_default();
            failures::is_about_folder(row.job.details.failure, reason)
        });
        if !of_folder || self.folder_watch.is_some() {
            return;
        }
        let folder = self.folder.clone();
        self.folder_watch = Some(cx.spawn(async move |this, cx| {
            loop {
                let folder = folder.clone();
                let looked = cx
                    .background_executor()
                    .spawn(async move { can_write(&folder) });
                let is_blocked = !looked.await;
                let told = this.update(cx, |this, cx| {
                    if this.folder_blocked != is_blocked {
                        this.folder_blocked = is_blocked;
                        cx.notify();
                    }
                    if !is_blocked {
                        this.folder_watch = None;
                    }
                });
                if told.is_err() || !is_blocked {
                    return;
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
        }));
    }

    /// The one lasting matter of the whole app, under the toolbar: a problem
    /// before downloads that wait for their quality.
    pub(super) fn render_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        let banner = if self.folder_blocked {
            // It gets "Choose folder…" with the settings that can change it.
            let text = words::folder_blocked(&self.folder_name);
            Banner::new("folder", BannerKind::Error, text)
        } else {
            let waiting = self.waiting_banner()?;
            let choose = Button::new("choose-waiting", "Choose…")
                .focus_handle(&self.choosing.banner_button)
                .busy(waiting.is_busy)
                .on_press(cx.listener(|this, _, window, cx| this.choose_all(window, cx)));
            Banner::new("waiting", BannerKind::Info, words::waiting(waiting.count)).button(choose)
        };
        let at = div()
            .flex_none()
            .debug_selector(|| "banner".to_owned())
            .tab_place(TabPlace::Banner);
        Some(at.child(banner))
    }
}

/// How long the banner waits before it looks whether its problem is over.
const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// Whether a new file can be made in the folder. The way to know is to make
/// one: rights, a full table of files and a disk that was pulled out all look
/// different from outside.
fn can_write(folder: &Path) -> bool {
    let probe: PathBuf = folder.join(format!(".allmedia-write-test-{}", process::id()));
    let made = fs::create_dir_all(folder).and_then(|()| {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
    });
    match made {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(e) => e.kind() == io::ErrorKind::AlreadyExists && probe.exists(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Folders;

    #[test]
    fn a_folder_is_looked_at_without_leaving_a_trace() {
        let folders = Folders::new("can-write");
        let folder = folders.0.downloads.join("new");
        assert!(can_write(&folder));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        // A file stands where the folder should be.
        let file = folders.0.data.join("file");
        fs::write(&file, "").unwrap();
        assert!(!can_write(&file));
    }
}
