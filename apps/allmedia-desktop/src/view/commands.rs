//! What can be done with downloads: one description of each command, for
//! the row menu and for the Download menu of the menu bar. Both have the
//! same items in the same order. One that would do nothing now is left out of
//! the row menu, and disabled in the menu bar, whose items keep their places.

use std::rc::Rc;

use allmedia_core::JobId;
use gpui::{Action, Context, Window};

use super::{
    MainView, each, keys,
    model::{Downloads, Toggle},
    words::{self, key},
};
use crate::ui::{MenuEntry, MenuItem};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Pause,
    Resume,
    Retry,
    StartNow,
    ChooseQuality,
    ImportCookies,
    /// Open the page of a download whose link has expired.
    FreshLink,
    /// Go on with a link that the user has.
    UseLink,
    Open,
    Reveal,
    CopyLink,
    CopyDetails,
    /// The pieces of a torrent one after the other, or as they come.
    InOrder,
    StopSeeding,
    SeedAgain,
    Remove,
    DeleteFiles,
}

/// What choosing is called of torrents.
pub(super) const CHOOSE_FILES: &str = "Choose files…";

/// The commands in the order of the menus, with a line between the groups.
///
/// The first is what Space does, `toggle`: it pauses, or resumes when nothing
/// can be paused, or tries again when all there is to resume has failed.
pub(super) fn groups(toggle: Command) -> [Vec<Command>; 4] {
    use Command as C;
    [
        vec![
            toggle,
            C::StartNow,
            C::ChooseQuality,
            C::ImportCookies,
            C::FreshLink,
            C::UseLink,
        ],
        vec![C::Open, C::Reveal, C::CopyLink, C::CopyDetails],
        vec![C::InOrder, C::StopSeeding, C::SeedAgain],
        vec![C::Remove, C::DeleteFiles],
    ]
}

impl Command {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::Retry => "Retry",
            Self::StartNow => "Start now",
            Self::ChooseQuality => "Choose quality…",
            Self::ImportCookies => "Import cookies…",
            Self::FreshLink => "Get a fresh link",
            Self::UseLink => "Use another link…",
            Self::Open => "Open",
            Self::Reveal => words::SHOW_IN_FOLDER,
            Self::CopyLink => "Copy link",
            Self::CopyDetails => "Copy details",
            Self::InOrder => "Download in order",
            Self::StopSeeding => "Stop seeding",
            Self::SeedAgain => "Seed again",
            Self::Remove => "Remove from list",
            Self::DeleteFiles => "Delete file…",
        }
    }

    /// The key that does the same while the list has the focus. Space does
    /// `toggle`.
    fn shortcut(self, toggle: Self) -> Option<&'static str> {
        match self {
            _ if self == toggle => Some(key::TOGGLE),
            Self::Open => Some(key::OPEN),
            Self::Reveal => Some(key::REVEAL),
            Self::CopyLink => Some(key::COPY),
            Self::Remove => Some(key::REMOVE),
            Self::Pause
            | Self::Resume
            | Self::Retry
            | Self::StartNow
            | Self::ChooseQuality
            | Self::ImportCookies
            | Self::FreshLink
            | Self::UseLink
            | Self::CopyDetails
            | Self::InOrder
            | Self::StopSeeding
            | Self::SeedAgain
            | Self::DeleteFiles => None,
        }
    }

    /// What the item in the menu bar runs. Copying a link has its item in
    /// the Edit menu there, and what only torrents have is in their row menu.
    ///
    /// An item with a single key only works where the key does, and the menu
    /// is for wherever the focus is. So it names the key while the list has
    /// the focus, and else runs an action that has none. `toggle` is what
    /// Space does.
    pub(super) fn action(self, toggle: Self, in_list: bool) -> Option<Box<dyn Action>> {
        Some(match self {
            _ if self == toggle && in_list => Box::new(keys::ToggleSelected),
            Self::Pause | Self::Resume => Box::new(keys::ToggleFromMenu),
            Self::Retry => Box::new(keys::RetrySelected),
            Self::StartNow => Box::new(keys::StartSelectedNow),
            Self::ChooseQuality => Box::new(keys::ChooseQuality),
            Self::ImportCookies => Box::new(keys::ImportCookies),
            Self::FreshLink => Box::new(keys::GetFreshLink),
            Self::UseLink => Box::new(keys::UseAnotherLink),
            Self::Open => Box::new(keys::OpenFromMenu),
            Self::Reveal => Box::new(keys::RevealSelected),
            Self::CopyLink | Self::InOrder | Self::StopSeeding | Self::SeedAgain => return None,
            Self::CopyDetails => Box::new(keys::CopyDetails),
            Self::Remove if in_list => Box::new(keys::RemoveSelected),
            Self::Remove => Box::new(keys::RemoveFromMenu),
            Self::DeleteFiles => Box::new(keys::DeleteFiles),
        })
    }
}

impl Downloads {
    /// Whether the command would do something with these downloads.
    pub(super) fn allows(&self, command: Command, ids: &[JobId]) -> bool {
        match command {
            Command::Pause => !self.pausable(ids).is_empty(),
            Command::Resume => !self.resumable(ids).is_empty(),
            Command::Retry | Command::CopyDetails => !self.failed(ids).is_empty(),
            Command::Open | Command::Reveal | Command::DeleteFiles => {
                !self.with_file(ids).is_empty()
            }
            Command::CopyLink | Command::Remove => {
                ids.iter().any(|&id| self.position(id).is_some())
            }
            Command::ChooseQuality => !self.waiting_of(ids).is_empty(),
            Command::ImportCookies => !self.may_need_login(ids).is_empty(),
            Command::FreshLink => self.needs_link(ids, true).is_some(),
            Command::UseLink => self.needs_link(ids, false).is_some(),
            Command::StartNow => !self.queued(ids).is_empty(),
            Command::InOrder => !self.with_order(ids).is_empty(),
            Command::StopSeeding => !self.sending(ids).is_empty(),
            Command::SeedAgain => !self.sent(ids).is_empty(),
        }
    }

    /// What the command is called for these downloads.
    fn label(&self, command: Command, ids: &[JobId]) -> &'static str {
        match command {
            Command::ChooseQuality if self.choose_files(ids) => CHOOSE_FILES,
            Command::CopyLink if self.have_magnets(ids) => "Copy magnet link",
            command => command.label(),
        }
    }

    /// What the first place of the menus does to these downloads.
    pub(super) fn toggle_command(&self, ids: &[JobId]) -> Command {
        match self.toggle(ids) {
            Some(Toggle::Resume(ids)) if self.failed(&ids).len() == ids.len() => Command::Retry,
            Some(Toggle::Resume(_)) => Command::Resume,
            Some(Toggle::Pause(_)) | None => Command::Pause,
        }
    }
}

/// What can be done with the selected downloads, and with all of them.
///
/// It is worked out when something has changed and not in each drawing: while
/// something moves there are many of them in a second.
pub(super) struct Offers {
    /// What the first place of the menus does.
    pub(super) toggle: Command,
    allowed: Vec<Command>,
    /// The choice that they wait for is one of files.
    pub(super) choose_files: bool,
    pub(super) can_pause_all: bool,
    pub(super) can_resume_all: bool,
}

impl Offers {
    fn new(list: &Downloads, selected: &[JobId]) -> Self {
        let toggle = list.toggle_command(selected);
        let every = groups(toggle).into_iter().flatten();
        Self {
            toggle,
            allowed: every
                .filter(|&command| list.allows(command, selected))
                .collect(),
            choose_files: list.choose_files(selected),
            can_pause_all: list.any_can_pause(),
            can_resume_all: list.any_can_resume(),
        }
    }

    pub(super) fn allow(&self, command: Command) -> bool {
        self.allowed.contains(&command)
    }
}

impl MainView {
    pub(super) fn offers(&mut self) -> Rc<Offers> {
        if let Some(offers) = &self.offers {
            return offers.clone();
        }
        let offers = Rc::new(Offers::new(&self.list, &self.selected()));
        self.offers = Some(offers.clone());
        offers
    }

    /// The items of the row menu for these downloads: those that would do
    /// something, and a line only between two of them. They act on the
    /// downloads it was opened for, whatever is selected when one is chosen.
    pub(super) fn row_menu_entries(&self, ids: &[JobId], cx: &mut Context<Self>) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        let toggle = self.list.toggle_command(ids);
        for mut group in groups(toggle) {
            let group_is_torrents = group.contains(&Command::InOrder);
            group.retain(|&command| self.list.allows(command, ids));
            // What only torrents have begins with their limits.
            let limits = match group_is_torrents {
                true => self.limit_entries(ids, cx),
                false => Vec::new(),
            };
            if !entries.is_empty() && !(group.is_empty() && limits.is_empty()) {
                entries.push(MenuEntry::Separator);
            }
            entries.extend(limits);
            for command in group {
                let label = self.list.label(command, ids);
                let (main, of) = (cx.weak_entity(), ids.to_vec());
                let mut item = MenuItem::new(label).on_choose(move |window, cx| {
                    // The window is there, or there would be no menu.
                    let _ = main.update(cx, |main, cx| main.perform(command, &of, window, cx));
                });
                if let Some(shortcut) = command.shortcut(toggle) {
                    item = item.shortcut(shortcut);
                }
                if command == Command::InOrder {
                    item = item.checked(self.list.are_in_order(ids));
                }
                if command == Command::DeleteFiles {
                    item = item.destructive();
                }
                entries.push(item.into());
            }
        }
        entries
    }

    /// Starts these downloads before their turn, or their time.
    pub(super) fn start_now(&mut self, ids: Vec<JobId>, cx: &mut Context<Self>) {
        self.user_has_more(cx);
        self.run(cx, async move |core| {
            each(ids, "started", async |id| core.start_now(id).await).await
        });
    }

    /// Does this with these downloads: with those of them that are still
    /// there and that it can be done to.
    pub(super) fn perform(
        &mut self,
        command: Command,
        ids: &[JobId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            Command::Pause => self.pause_each(self.list.pausable(ids), cx),
            Command::Resume => self.resume_each(self.list.resumable(ids), cx),
            Command::Retry => self.resume_each(self.list.failed(ids), cx),
            Command::Open => {
                if let Some(id) = self.list.finished(ids, self.selection.cursor()) {
                    self.open(id, cx);
                }
            }
            Command::Reveal => {
                if let Some(id) = self.list.finished(ids, self.selection.cursor()) {
                    self.reveal(id, cx);
                }
            }
            Command::CopyLink => {
                let links = self.list.links(ids);
                let said = match (self.list.have_magnets(ids), links.contains('\n')) {
                    (true, true) => "Magnet links copied.",
                    (true, false) => "Magnet link copied.",
                    (false, true) => "Links copied.",
                    (false, false) => "Link copied.",
                };
                self.copy(links, said, cx);
            }
            Command::CopyDetails => {
                let report = self.list.failure_report(ids, &self.surroundings());
                self.copy(report, "Details copied.", cx);
            }
            Command::Remove => self.ask_to_remove(ids, window, cx),
            Command::DeleteFiles => self.ask_to_delete(ids, window, cx),
            Command::ChooseQuality => self.choose_quality(ids, window, cx),
            Command::ImportCookies => self.import_cookies(ids, window, cx),
            Command::FreshLink => self.get_fresh_link(ids, cx),
            Command::UseLink => self.use_another_link(ids, window, cx),
            Command::StartNow => self.start_now(self.list.queued(ids), cx),
            Command::InOrder => {
                let in_order = !self.list.are_in_order(ids);
                let ids = self.list.with_order(ids);
                self.run(cx, async move |core| {
                    let set = async |id| core.set_sequential(id, in_order).await;
                    each(ids, "changed", set).await
                });
            }
            Command::StopSeeding => {
                let ids = self.list.sending(ids);
                self.run(cx, async move |core| {
                    each(ids, "stopped", async |id| core.stop_seeding(id).await).await
                });
            }
            Command::SeedAgain => self.resume_each(self.list.sent(ids), cx),
        }
    }

    pub(super) fn perform_on_selected(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected();
        self.perform(command, &selected, window, cx);
    }

    /// What Space does.
    pub(super) fn toggle_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selected();
        self.perform(self.list.toggle_command(&selected), &selected, window, cx);
    }
}
