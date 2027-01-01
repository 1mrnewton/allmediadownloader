//! The macOS menu bar. The menus are the system's own; this is what they
//! hold. Other systems have no menu bar: there the same actions are reached
//! by their keys and in the window.
//!
//! An item that can't act now is disabled, never left out, so a menu does
//! not change under the hand. Only the first of the Download menu follows the
//! selection: it is Pause, Resume or Retry. The system asks for each item
//! whether its action has a handler.

use gpui::{App, Menu, MenuItem, OsAction};

use super::{
    commands::{self, Command},
    keys,
};
use crate::{input, log::OpenLog};

/// What in the menus follows the window. The menu bar is set again only when
/// a part of it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Labels {
    /// What Space does to the selection: pause, resume or retry.
    pub(super) toggle: Command,
    /// What is selected waits for a choice of files, not of a quality.
    pub(super) choose_files: bool,
    /// Nothing is left to pause: the item resumes all.
    pub(super) resumes_all: bool,
    /// The list has the focus, so its single keys act.
    pub(super) in_list: bool,
    /// The details pane is open: the item closes it.
    pub(super) has_details: bool,
    /// The app looks for updates. Without that there is no item for it, for it
    /// would be disabled for good.
    pub(super) has_updates: bool,
}

pub(super) fn set(labels: Labels, cx: &App) {
    if cfg!(target_os = "macos") {
        cx.set_menus(menus(labels));
    }
}

pub(super) const APP: &str = "All Media Downloader";

fn menus(labels: Labels) -> Vec<Menu> {
    let line = MenuItem::separator;
    let pick = |now: bool, then: &'static str, otherwise: &'static str| {
        if now { then } else { otherwise }
    };
    // All that a row menu can have, with one about all downloads between them.
    let mut download = Vec::new();
    for group in commands::groups(labels.toggle) {
        let is_last = group.contains(&Command::Remove);
        let items = group.into_iter().filter_map(|command| {
            let name = match command {
                Command::ChooseQuality if labels.choose_files => commands::CHOOSE_FILES,
                command => command.label(),
            };
            Some(MenuItem::Action {
                name: name.into(),
                action: command.action(labels.toggle, labels.in_list)?,
                os_action: None,
            })
        });
        let items: Vec<_> = items.collect();
        if items.is_empty() {
            continue;
        }
        if is_last {
            download.push(line());
            download.push(MenuItem::action(
                pick(labels.resumes_all, "Resume all", "Pause all"),
                keys::TogglePauseAll,
            ));
        }
        if !download.is_empty() {
            download.push(line());
        }
        download.extend(items);
    }
    let mut app = vec![
        MenuItem::action(format!("About {APP}"), keys::ShowAbout),
        line(),
        MenuItem::action("Settings…", keys::OpenSettings),
    ];
    if labels.has_updates {
        app.push(MenuItem::action(
            "Check for updates…",
            keys::CheckForUpdates,
        ));
    }
    app.extend([
        line(),
        MenuItem::action(format!("Hide {APP}"), keys::HideApp),
        MenuItem::action("Hide others", keys::HideOtherApps),
        MenuItem::action("Show all", keys::ShowAllApps),
        line(),
        MenuItem::action(format!("Quit {APP}"), crate::Quit),
    ]);
    vec![
        menu(APP, app),
        menu(
            "File",
            vec![
                MenuItem::action("Add link", keys::FocusLink),
                MenuItem::action("Add link from clipboard", keys::AddFromClipboard),
                MenuItem::action("Open torrent file…", keys::OpenTorrentFile),
                line(),
                MenuItem::action("Close window", keys::CloseWindow),
            ],
        ),
        menu(
            "Edit",
            vec![
                MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
                line(),
                MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
                MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
                MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
                MenuItem::os_action("Select all", input::SelectAll, OsAction::SelectAll),
            ],
        ),
        menu(
            "View",
            vec![
                MenuItem::action(
                    pick(labels.has_details, "Hide details", "Show details"),
                    keys::ToggleDetails,
                ),
                line(),
                MenuItem::action("All", keys::FilterAll),
                MenuItem::action("Active", keys::FilterActive),
                MenuItem::action("Paused", keys::FilterPaused),
                MenuItem::action("Done", keys::FilterDone),
                MenuItem::action("Needs attention", keys::FilterNeedsAttention),
                // The system adds full screen to the menu of this name by
                // itself; one of ours would be the second.
            ],
        ),
        menu("Download", download),
        menu(
            // gpui hands the menu of this name to the system as the one
            // that lists the windows.
            "Window",
            vec![
                MenuItem::action("Minimise", keys::MinimiseWindow),
                MenuItem::action("Zoom", keys::ZoomWindow),
                line(),
                MenuItem::action(APP, keys::ShowWindow),
                MenuItem::action("Bring all to front", keys::BringAllToFront),
            ],
        ),
        menu(
            "Help",
            vec![
                MenuItem::action(format!("{APP} help"), keys::OpenHelp),
                MenuItem::action("Report a problem…", keys::ReportProblem),
                line(),
                MenuItem::action("Open log", OpenLog),
                MenuItem::action("Open data folder", keys::OpenDataFolder),
            ],
        ),
    ]
}

fn menu(name: &'static str, items: Vec<MenuItem>) -> Menu {
    Menu {
        name: name.into(),
        items,
    }
}

#[cfg(test)]
mod tests {
    use gpui::Keystroke;

    use super::*;

    const REST: Labels = Labels {
        toggle: Command::Pause,
        choose_files: false,
        resumes_all: false,
        in_list: false,
        has_details: false,
        has_updates: false,
    };

    fn names(menu: &Menu) -> Vec<String> {
        let items = menu.items.iter().filter_map(|item| match item {
            MenuItem::Action { name, .. } => Some(name.to_string()),
            _ => None,
        });
        items.collect()
    }

    #[test]
    fn the_menus_hold_what_the_design_names() {
        let menus = menus(REST);
        let held: Vec<(&str, String)> = menus
            .iter()
            .map(|menu| (menu.name.as_ref(), names(menu).join(" · ")))
            .collect();
        // Left out are the items of later milestones, and full screen,
        // which the system adds itself.
        let expected = [
            (
                APP,
                "About All Media Downloader · Settings… · Hide All Media Downloader · \
                 Hide others · Show all · Quit All Media Downloader",
            ),
            (
                "File",
                "Add link · Add link from clipboard · Open torrent file… · Close window",
            ),
            ("Edit", "Undo · Redo · Cut · Copy · Paste · Select all"),
            (
                "View",
                "Show details · All · Active · Paused · Done · Needs attention",
            ),
            (
                "Download",
                "Pause · Start now · Choose quality… · Import cookies… · \
                 Get a fresh link · Use another link… · Open · Show in Finder · Copy details · Pause all · Remove from list · Delete file…",
            ),
            (
                "Window",
                "Minimise · Zoom · All Media Downloader · Bring all to front",
            ),
            (
                "Help",
                "All Media Downloader help · Report a problem… · Open log · Open data folder",
            ),
        ];
        for ((name, items), (expected_name, expected_items)) in held.iter().zip(expected) {
            assert_eq!((*name, items.as_str()), (expected_name, expected_items));
        }
        assert_eq!(held.len(), expected.len());
    }

    #[test]
    fn one_looks_for_updates_where_there_are_any() {
        let app = |has_updates| {
            let labels = Labels {
                has_updates,
                ..REST
            };
            names(&menus(labels)[0])
        };
        let without = app(false);
        assert!(!without.iter().any(|name| name.contains("updates")));
        let with = app(true);
        assert_eq!(with[1..3], ["Settings…", "Check for updates…"]);
        assert_eq!(with.len(), without.len() + 1);
    }

    #[test]
    fn a_menu_neither_starts_nor_ends_with_a_line() {
        for menu in menus(REST) {
            let ends = [menu.items.first(), menu.items.last()];
            for item in ends {
                assert!(
                    matches!(item, Some(MenuItem::Action { .. })),
                    "{}",
                    menu.name
                );
            }
        }
    }

    #[test]
    fn the_words_follow_what_the_action_would_do() {
        let download = |labels| names(&menus(labels)[4]);
        let rest = download(REST);
        assert!(rest.contains(&"Pause".to_owned()) && rest.contains(&"Pause all".to_owned()));
        let paused = download(Labels {
            toggle: Command::Resume,
            resumes_all: true,
            in_list: true,
            ..REST
        });
        assert!(paused.contains(&"Resume".to_owned()));
        assert!(paused.contains(&"Resume all".to_owned()));
        // It is one item, whatever it says.
        let failed = download(Labels {
            toggle: Command::Retry,
            ..REST
        });
        assert_eq!(failed[..2], ["Retry", "Start now"]);
        assert_eq!((rest.len(), paused.len()), (failed.len(), failed.len()));
        let of_files = download(Labels {
            choose_files: true,
            ..REST
        });
        assert_eq!(of_files[2], "Choose files…");
        let with_details = Labels {
            has_details: true,
            ..REST
        };
        assert_eq!(names(&menus(with_details)[3])[0], "Hide details");
    }

    /// Away from the list, then in it.
    fn every_focus() -> [Labels; 2] {
        [false, true].map(|in_list| Labels { in_list, ..REST })
    }

    /// Each item of the menus with the key it shows.
    fn keys_shown(labels: Labels) -> Vec<(String, Keystroke)> {
        let bindings = keys::all_bindings();
        let menus = menus(labels);
        let items = menus.iter().flat_map(|menu| &menu.items);
        let shown = items.filter_map(|item| {
            let MenuItem::Action { name, action, .. } = item else {
                return None;
            };
            let first = bindings
                .iter()
                .find(|binding| binding.action().partial_eq(action.as_ref()))?;
            Some((name.to_string(), first.keystrokes()[0].inner().clone()))
        });
        shown.collect()
    }

    /// gpui knows some key names only. Of another it makes the first letter
    /// the item's key: with "enter", a bare E would open the file.
    #[test]
    fn every_key_of_an_item_is_one_the_menu_can_show() {
        let known = ["space", "backspace", "delete", "escape", "up", "down"];
        for (name, stroke) in every_focus().into_iter().flat_map(keys_shown) {
            let key = stroke.key.as_str();
            assert!(
                key.chars().count() == 1 || known.contains(&key),
                "{name} would show the first letter of {key:?}"
            );
        }
    }

    /// The system gives a key to the menu before the window. In the link
    /// field Space and Delete must type.
    #[test]
    fn a_single_key_is_in_the_menu_only_while_the_list_has_the_focus() {
        let single = |labels| -> Vec<String> {
            let shown = keys_shown(labels).into_iter();
            let single = shown.filter(|(_, stroke)| !stroke.modifiers.modified());
            single.map(|(name, _)| name).collect()
        };
        let [elsewhere, in_list] = every_focus();
        assert!(single(elsewhere).is_empty(), "{:?}", single(elsewhere));
        assert_eq!(single(in_list), ["Pause", "Remove from list"]);
        let on_failed = Labels {
            toggle: Command::Retry,
            ..in_list
        };
        assert_eq!(single(on_failed), ["Retry", "Remove from list"]);
    }
}
