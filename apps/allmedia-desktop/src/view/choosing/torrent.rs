//! The torrent sheet in the window (§5.20). It takes its turn with the format
//! sheet: the same rounds ask, and one of the two is open at a time.

use std::path::{Path, PathBuf};

use allmedia_core::{Choice, CoreError, DiskProblem, JobId, TorrentInfo};
use gpui::{AsyncApp, Context, DismissEvent, Entity, Subscription, Task, Window, prelude::*};
use tracing::warn;

use super::{
    super::{model::Row, needs, questions::NotTaken, words},
    MainView, Opened, keys,
};
use crate::{
    refused::SAME_TORRENT,
    torrents::{DiskSpace, Message, Options, Torrent, TorrentEvent, TorrentFile, TorrentSheet},
    ui::{Toast, ToastKind},
};

const NOT_WAITING: &str = "This download doesn’t wait for a choice any more.";

pub(super) struct OpenTorrent {
    pub(super) id: JobId,
    /// The torrent has been added once more, and this says so. There is
    /// nothing to choose.
    is_listed: bool,
    pub(super) sheet: Entity<TorrentSheet>,
    /// The folder it had when the sheet opened.
    before: PathBuf,
    /// What the core calls each file of the sheet.
    files: Vec<usize>,
    /// The core's answer to what was pressed.
    pub(super) answer: Option<Task<()>>,
    /// The system's picker, open for a folder for this sheet, and the core
    /// taking that folder.
    picking: Option<Task<()>>,
    _events: [Subscription; 2],
}

impl OpenTorrent {
    /// Whether the sheet is no longer of use once its download does not wait.
    pub(super) fn is_question(&self) -> bool {
        !self.is_listed && self.answer.is_none()
    }
}

/// What the sheet shows of a torrent, and what the core calls each of its
/// files: what only fills pieces up has a number too, and is no file.
fn offer_of(info: &TorrentInfo) -> (Torrent, Vec<usize>) {
    let files = info.files.iter().map(|file| TorrentFile {
        path: file.path.clone(),
        size: file.length,
    });
    let torrent = Torrent {
        name: info.name.clone(),
        trackers: info.trackers.len(),
        files: files.collect(),
    };
    (torrent, info.files.iter().map(|file| file.index).collect())
}

impl MainView {
    /// What the core knows of the disk that this folder is on.
    fn space_in(&self, folder: &Path) -> Option<DiskSpace> {
        let disk = self.conditions.disk_of(folder)?;
        let name = needs::called(disk, &self.conditions);
        Some(DiskSpace {
            disk: name.unwrap_or_else(|| "the disk".to_owned()).into(),
            free: disk.free,
        })
    }

    pub(super) fn open_torrent(
        &mut self,
        id: JobId,
        info: &TorrentInfo,
        is_listed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (torrent, files) = offer_of(info);
        let own = self.list.get(id).and_then(Row::folder);
        let folder = own.unwrap_or(&self.folder).to_owned();
        let options = Options {
            space: self.space_in(&folder),
            folder: folder.clone(),
        };
        let sheet = cx.new(|cx| TorrentSheet::new(&torrent, options, window, cx));
        if is_listed {
            sheet.update(cx, |sheet, cx| {
                sheet.set_message(Some(Message::AlreadyListed), cx);
            });
        }
        let events = [
            cx.subscribe_in(&sheet, window, |this, from, event, window, cx| {
                if this.choosing.torrent_sheet().as_ref() == Some(from) {
                    this.on_torrent_sheet(event, window, cx);
                }
            }),
            cx.subscribe_in(
                &sheet,
                window,
                |this, gone, _: &DismissEvent, window, cx| {
                    if this.choosing.torrent_sheet().as_ref() == Some(gone) {
                        this.choosing.torrent = None;
                        this.next_sheet(window, cx);
                        cx.notify();
                    }
                },
            ),
        ];
        self.choosing.torrent = Some(OpenTorrent {
            id,
            is_listed,
            sheet,
            before: folder,
            files,
            answer: None,
            picking: None,
            _events: events,
        });
        cx.notify();
    }

    fn on_torrent_sheet(
        &mut self,
        event: &TorrentEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TorrentEvent::Download {
                files,
                folder,
                in_order,
            } => self.send_files(files, folder.clone(), *in_order, window, cx),
            TorrentEvent::ShowIt => {
                let Some(open) = &self.choosing.torrent else {
                    return;
                };
                let id = open.id;
                // The keyboard goes to the row.
                self.choosing.back = None;
                self.close_sheet(window, cx);
                self.show_row(id, window, cx);
            }
            TorrentEvent::Cancel => {
                let Some(open) = &self.choosing.torrent else {
                    return;
                };
                if open.is_listed {
                    return;
                }
                let not_taken = self.choosing.questions.cancel();
                if not_taken == NotTaken::KeepWaiting {
                    self.put_folder_back(cx);
                }
                self.put_away(not_taken, cx);
            }
            TorrentEvent::ChangeFolder => self.pick_for_torrent(window, cx),
        }
    }

    /// The torrent of the open sheet goes on waiting, and has the folder it
    /// had before.
    fn put_folder_back(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.choosing.torrent else {
            return;
        };
        if open.sheet.read(cx).folder() != open.before {
            let (id, before) = (open.id, open.before.clone());
            self.run(cx, async move |core| core.set_folder(id, before).await);
        }
    }

    /// Lets go of the open sheet, because the window goes: what is pressed in
    /// a sheet is heard only in the window it opened in. The torrent waits on,
    /// unless its files are chosen: the core is still told of that.
    pub(super) fn leave_torrent(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &mut self.choosing.torrent else {
            return;
        };
        if let Some(answer) = open.answer.take() {
            answer.detach();
        } else if !open.sheet.read(cx).is_closing() {
            self.put_folder_back(cx);
        }
        self.choosing.torrent = None;
    }

    fn send_files(
        &mut self,
        places: &[usize],
        folder: PathBuf,
        sequential: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.choosing.torrent else {
            return;
        };
        let files = places.iter().filter_map(|at| open.files.get(*at).copied());
        let choice = Choice::Torrent {
            files: files.collect(),
            folder: Some(folder.clone()),
            sequential,
            seed_limit: None,
        };
        let (core, id, sheet) = (self.core.clone(), open.id, open.sheet.clone());
        open.answer = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = core.choose(id, choice).await;
            if let Err(e) = &answer {
                warn!("a choice of files was refused: {e}");
            }
            let mut is_heard = false;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.choosing.torrent_sheet().as_ref() != Some(&sheet) {
                    return;
                }
                is_heard = true;
                match &answer {
                    Ok(()) => {
                        this.note_answered(id, cx);
                        this.close_sheet(window, cx);
                    }
                    Err(e) => this.files_refused(e, &folder, window, cx),
                }
            });
            if is_heard {
                return;
            }
            // The sheet has gone with its window, and the choice counts all
            // the same. What goes through `cx` itself needs the window.
            let app: &mut AsyncApp = cx;
            let _ = this.update(app, |this, cx| match &answer {
                Ok(()) => this.note_answered(id, cx),
                Err(e) => this.files_refused_unseen(e, &folder, &sheet, cx),
            });
        }));
    }

    /// As [`Self::files_refused`], in a toast: the sheet can't say it any
    /// more. The torrent waits on.
    fn files_refused_unseen(
        &mut self,
        error: &CoreError,
        folder: &Path,
        sheet: &Entity<TorrentSheet>,
        cx: &mut Context<Self>,
    ) {
        let space = self.space_in(folder).filter(|_| is_full(error));
        let no_space = space.and_then(|space| {
            sheet.update(cx, |sheet, cx| {
                sheet.set_message(Some(Message::NoSpace(space)), cx);
                sheet.message_text()
            })
        });
        self.complain(no_space.unwrap_or_else(|| refused(error)), cx);
    }

    fn files_refused(
        &mut self,
        error: &CoreError,
        folder: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let space = self.space_in(folder);
        let Some(open) = &mut self.choosing.torrent else {
            return;
        };
        open.answer = None;
        let sheet = open.sheet.clone();
        match (error, space) {
            (e, Some(space)) if is_full(e) => sheet.update(cx, |sheet, cx| {
                sheet.set_message(Some(Message::NoSpace(space)), cx);
            }),
            // Somebody was faster, or it is gone.
            (e @ (CoreError::NotAllowed(_) | CoreError::NoSuchJob(_)), _) => {
                self.complain(refused(e), cx);
                self.close_sheet(window, cx);
            }
            (e, _) => {
                self.complain(refused(e), cx);
                sheet.update(cx, |sheet, cx| sheet.set_busy(false, cx));
            }
        }
        // It may have gone while it was told.
        self.look_after_sheets(Vec::new(), cx);
    }

    /// Asks for a folder for the torrent of the open sheet. While the picker
    /// is open there is no second one for it.
    fn pick_for_torrent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_free = |open: &&OpenTorrent| open.picking.is_none();
        let Some(id) = self.choosing.torrent.as_ref().filter(is_free).map(|o| o.id) else {
            return;
        };
        let picking = self.pick_folder(
            move |this, folder, cx| match folder {
                Some(folder) => this.move_torrent(id, folder, cx),
                None => {
                    if let Some(open) = &mut this.choosing.torrent {
                        open.picking = None;
                    }
                }
            },
            window,
            cx,
        );
        if let Some(open) = &mut self.choosing.torrent {
            open.picking = Some(picking);
        }
    }

    /// The torrent goes to this folder. The core is told at once and not with
    /// the choice: it tells how much space there is on the disks of the
    /// folders it knows. [`MainView::renew_space`] hears of it.
    fn move_torrent(&mut self, id: JobId, folder: PathBuf, cx: &mut Context<Self>) {
        let core = self.core.clone();
        let moving = cx.spawn({
            let folder = folder.clone();
            async move |this, cx| {
                let moved = core.set_folder(id, folder).await;
                let _ = this.update(cx, |this, cx| {
                    if let Err(e) = moved {
                        this.show_error(&e, cx);
                    }
                    if let Some(open) = &mut this.choosing.torrent {
                        open.picking = None;
                    }
                });
            }
        });
        let space = self.space_in(&folder);
        if let Some(open) = &mut self.choosing.torrent {
            // The task before this one ends with this call.
            drop(open.picking.replace(moving));
            open.sheet
                .update(cx, |sheet, cx| sheet.set_folder(folder, space, cx));
        }
    }

    /// The core has looked at the disks.
    pub(in crate::view) fn renew_space(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.choosing.torrent else {
            return;
        };
        let sheet = open.sheet.clone();
        let folder = sheet.read(cx).folder().to_owned();
        let space = self.space_in(&folder);
        sheet.update(cx, |sheet, cx| sheet.set_folder(folder, space, cx));
    }

    // ---- a torrent that is in the list ---------------------------------------

    /// This torrent was added once more. Its sheet says so if one may open by
    /// itself and it is known what is in it, and else a toast.
    pub(in crate::view) fn tell_of_same_torrent(&mut self, id: JobId, cx: &mut Context<Self>) {
        let core = self.core.clone();
        cx.spawn(async move |this, cx| {
            let known = core.torrent(id).await.ok();
            let known = known.filter(|details| !details.info.files.is_empty());
            let _ = this.update(cx, |this, cx| {
                // No sheet opens without a window. The toast is there when
                // it comes back.
                let Some(window) = this.window else {
                    this.say_same_torrent(id, cx);
                    return;
                };
                let main = cx.weak_entity();
                keys::on_window(window, cx, move |window, cx| {
                    let _ = main.update(cx, |this, cx| {
                        let may_open = this.choosing.reading.is_none()
                            && Opened::ByItself.may_open(this.around(None, window, cx));
                        match known.filter(|_| may_open) {
                            Some(details) => {
                                this.choosing.back = window.focused(cx);
                                this.open_torrent(id, &details.info, true, window, cx);
                            }
                            None => this.say_same_torrent(id, cx),
                        }
                    });
                });
            });
        })
        .detach();
    }

    fn say_same_torrent(&mut self, id: JobId, cx: &mut Context<Self>) {
        let main = cx.weak_entity();
        let show = move |window: &mut Window, cx: &mut gpui::App| {
            let _ = main.update(cx, |this, cx| this.show_row(id, window, cx));
        };
        let toast = Toast::new(ToastKind::Warning, SAME_TORRENT).action("Show it", show);
        self.toasts.update(cx, |toasts, cx| toasts.show(toast, cx));
    }
}

fn is_full(error: &CoreError) -> bool {
    let CoreError::Failed(why) = error else {
        return false;
    };
    matches!(why.facts.disk, Some(DiskProblem::Full { .. }))
}

/// Why a choice of files was not taken.
fn refused(error: &CoreError) -> String {
    match error {
        CoreError::NotAllowed(_) => NOT_WAITING.to_owned(),
        e => words::error_text(e),
    }
}
