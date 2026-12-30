//! What the window says and asks beside the rows (§5.12, §5.14): toasts for
//! an action that has no row to show how it went, a banner for a problem that
//! lasts, and a dialog before something is lost.

use std::{
    cell::RefCell,
    fs, io,
    path::{Path, PathBuf},
    process,
    time::Duration,
};

use allmedia_core::{CoreError, FailureKind, JobId};
use gpui::{App, Context, DismissEvent, Entity, SharedString, Subscription, Task, Window};
use tracing::warn;

use super::{MainView, each, failures, model::Question, words};
use crate::{
    refused::Refused,
    settings::{PathKind, save_to},
    ui::{Dialog, DialogEvent, DialogText, Toast, ToastKind},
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
        self.tell_of_refused(refused, cx);
    }

    /// Says why some of what was added is not in the list, where it can't be
    /// seen any more. A torrent that is there already is shown, and several
    /// are counted: that is no mistake either.
    pub(super) fn tell_of_refused(&mut self, refused: &Refused, cx: &mut Context<Self>) {
        match refused.same_torrents()[..] {
            [] => self.complain(refused.toast(), cx),
            [id] => self.tell_of_same_torrent(id, cx),
            _ => self.show(ToastKind::Warning, refused.toast().into(), cx),
        }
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
        let dialog = Dialog::open(text, question.is_danger, window, cx);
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
            let left = RefCell::new(Vec::new());
            let removed = each(ids, "removed", async |id| {
                let removed = core.remove(id, with_file.contains(&id)).await?;
                left.borrow_mut().extend(removed.left);
                Ok(())
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                match removed {
                    // One row that goes is seen to go.
                    Ok(()) if count > 1 => this.say(words::removed(count), cx),
                    Ok(()) => {}
                    Err(e) => this.show_error(&e, cx),
                }
                this.tell_of_left(left.take(), cx);
            });
        })
        .detach();
    }

    /// Says that these files were to be deleted and are still there: they are
    /// not the ones that were downloaded.
    fn tell_of_left(&mut self, left: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(first) = left.first().cloned() else {
            return;
        };
        let main = cx.weak_entity();
        let show = move |_: &mut Window, cx: &mut App| {
            let _ = main.update(cx, |this, cx| this.show_in_folder(&first, cx));
        };
        let toast = Toast::new(ToastKind::Warning, words::files_left(&left));
        self.toasts
            .update(cx, |toasts, cx| toasts.show(toast.action("Show", show), cx));
    }

    // ---- what the banner is about -------------------------------------------

    /// Looks into a failure that has just happened: when the folder can't be
    /// written to, the next download will fail as well, and the window says
    /// so until it is over.
    pub(super) fn note_failure(&mut self, id: JobId, cx: &mut Context<Self>) {
        let Some(row) = self.list.get(id) else {
            return;
        };
        let details = &row.job.details;
        let of_folder = failures::is_about_folder(details.failure, &details.facts);
        if details.failure == Some(FailureKind::NeedsFfmpeg) {
            // Whatever was found before.
            self.has_ffmpeg = false;
        }
        if row.is_about_login() {
            self.logins.seen.has_failed(id);
        }
        if of_folder && self.folder_watch.is_none() {
            self.watch_folder(cx);
        }
    }

    pub(super) fn look_for_ffmpeg(&self, cx: &mut Context<Self>) {
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            // It is an error if the core is stopping.
            if let Ok(found) = core.ffmpeg(false).await {
                let _ = this.update(cx, |this, cx| {
                    this.has_ffmpeg = found.used.is_some();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Looks whether files can be saved, until they can.
    pub(super) fn watch_folder(&mut self, cx: &mut Context<Self>) {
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

    /// Asks for a folder with the system's picker, and does `then` with the
    /// answer: `None` if no folder was chosen. The picker is a window of its
    /// own, and this one can be used while it is open. So the answer can come
    /// when nobody wants it any more: whoever asks drops the task then.
    pub(super) fn pick_folder(
        &mut self,
        then: impl FnOnce(&mut Self, Option<PathBuf>, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let picked = (self.pick_path.clone())(PathKind::Folder, window, cx);
        cx.spawn(async move |this, cx| {
            let picked = picked.await;
            let _ = this.update(cx, |this, cx| then(this, picked, cx));
        })
    }

    /// Has files saved in another folder from now on. While the picker is open
    /// there is no second one for this.
    pub(super) fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking.is_some() {
            return;
        }
        let set = |this: &mut Self, folder, cx: &mut Context<Self>| {
            this.picking = None;
            if let Some(folder) = folder {
                let change = save_to(folder, &this.downloads.system);
                this.run(cx, async move |core| core.change_setting(change).await);
            }
        };
        self.picking = Some(self.pick_folder(set, window, cx));
    }
}

/// How long the banner waits before it looks whether its problem is over.
const LOOK_AGAIN: Duration = Duration::from_secs(5);

/// Whether a new file can be made in the folder. The way to know is to make
/// one: rights, a full table of files and a disk that was pulled out all look
/// different from outside.
pub(crate) fn can_write(folder: &Path) -> bool {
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
