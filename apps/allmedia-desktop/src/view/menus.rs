//! The macOS menu bar. The menus are the system's own; this is what they
//! hold. Other systems have no menu bar: there the same actions are reached
//! by their keys and in the window.
//!
//! An item that can't act now is disabled, never left out, so a menu does
//! not change under the hand. The system asks for each item whether its
//! action has a handler.

use gpui::{App, Menu, MenuItem, OsAction};

use super::keys;
use crate::{input, log::OpenLog};

/// What in the menus follows the window. The menu bar is set again only when
/// a part of it changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Labels {
    /// Space would resume the selection, not pause it.
    pub(super) resumes: bool,
    /// Nothing is left to pause: the item resumes all.
    pub(super) resumes_all: bool,
    /// The list has the focus, so its single keys act.
    pub(super) in_list: bool,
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
    // An item with a single key only works where the key does, and the menu
    // is for wherever the focus is. So it names the key while the list has
    // the focus, and else runs an action that has none.
    let pause = pick(labels.resumes, "Resume", "Pause");
    let remove = "Remove from list";
    let (pause, remove) = if labels.in_list {
        (
            MenuItem::action(pause, keys::ToggleSelected),
            MenuItem::action(remove, keys::RemoveSelected),
        )
    } else {
        (
            MenuItem::action(pause, keys::ToggleFromMenu),
            MenuItem::action(remove, keys::RemoveFromMenu),
        )
    };
    vec![
        menu(
            APP,
            vec![
                MenuItem::action(format!("About {APP}"), keys::ShowAbout),
                line(),
                MenuItem::action("Settings…", keys::OpenSettings),
                line(),
                MenuItem::action(format!("Hide {APP}"), keys::HideApp),
                MenuItem::action("Hide others", keys::HideOtherApps),
                MenuItem::action("Show all", keys::ShowAllApps),
                line(),
                MenuItem::action(format!("Quit {APP}"), crate::Quit),
            ],
        ),
        menu(
            "File",
            vec![
                MenuItem::action("Add link", keys::FocusLink),
                MenuItem::action("Add link from clipboard", keys::AddFromClipboard),
                line(),
                MenuItem::action("Close window", keys::CloseWindow),
            ],
        ),
        menu(
            "Edit",
            vec![
                MenuItem::os_action("Undo", keys::Undo, OsAction::Undo),
                MenuItem::os_action("Redo", keys::Redo, OsAction::Redo),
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
                MenuItem::action("All", keys::FilterAll),
                MenuItem::action("Active", keys::FilterActive),
                MenuItem::action("Paused", keys::FilterPaused),
                MenuItem::action("Done", keys::FilterDone),
                MenuItem::action("Needs attention", keys::FilterNeedsAttention),
                // The system adds full screen to the menu of this name by
                // itself; one of ours would be the second.
            ],
        ),
        menu(
            "Download",
            vec![
                pause,
                MenuItem::action("Retry", keys::RetrySelected),
                MenuItem::action("Start now", keys::StartSelectedNow),
                MenuItem::action("Choose quality…", keys::ChooseQuality),
                line(),
                MenuItem::action("Open", keys::OpenFromMenu),
                MenuItem::action("Show in Finder", keys::RevealSelected),
                MenuItem::action("Copy details", keys::CopyDetails),
                line(),
                MenuItem::action(
                    pick(labels.resumes_all, "Resume all", "Pause all"),
                    keys::TogglePauseAll,
                ),
                line(),
                remove,
                MenuItem::action("Delete file…", keys::DeleteFiles),
            ],
        ),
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

    fn names(menu: &Menu) -> Vec<String> {
        let items = menu.items.iter().filter_map(|item| match item {
            MenuItem::Action { name, .. } => Some(name.to_string()),
            _ => None,
        });
        items.collect()
    }

    #[test]
    fn the_menus_hold_what_the_design_names() {
        let menus = menus(Labels::default());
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
            ("File", "Add link · Add link from clipboard · Close window"),
            ("Edit", "Undo · Redo · Cut · Copy · Paste · Select all"),
            ("View", "All · Active · Paused · Done · Needs attention"),
            (
                "Download",
                "Pause · Retry · Start now · Choose quality… · Open · Show in Finder · \
                 Copy details · Pause all · Remove from list · Delete file…",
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
    fn a_menu_neither_starts_nor_ends_with_a_line() {
        for menu in menus(Labels::default()) {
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
        let rest = download(Labels::default());
        assert!(rest.contains(&"Pause".to_owned()) && rest.contains(&"Pause all".to_owned()));
        let paused = download(Labels {
            resumes: true,
            resumes_all: true,
            in_list: true,
        });
        assert!(paused.contains(&"Resume".to_owned()));
        assert!(paused.contains(&"Resume all".to_owned()));
    }

    const EVERY_FOCUS: [Labels; 2] = [
        Labels {
            resumes: false,
            resumes_all: false,
            in_list: false,
        },
        Labels {
            resumes: false,
            resumes_all: false,
            in_list: true,
        },
    ];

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
        for (name, stroke) in EVERY_FOCUS.into_iter().flat_map(keys_shown) {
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
        let [elsewhere, in_list] = EVERY_FOCUS;
        assert!(single(elsewhere).is_empty(), "{:?}", single(elsewhere));
        assert_eq!(single(in_list), ["Pause", "Remove from list"]);
    }
}
