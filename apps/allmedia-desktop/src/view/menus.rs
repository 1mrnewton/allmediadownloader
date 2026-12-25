//! The macOS menu bar. The menus are the system's own; this is what they
//! hold. Other systems have no menu bar: there the same actions are reached
//! by their keys and in the window.

use gpui::{App, Menu, MenuItem, OsAction};

use super::keys;
use crate::{input, log::OpenLog};

/// The words in the menus that follow what the window shows. The menu bar is
/// set again only when one of them changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Labels {
    /// Space would resume the selection, not pause it.
    pub(super) resumes: bool,
    /// Nothing is left to pause: the item resumes all.
    pub(super) resumes_all: bool,
}

pub(super) fn set(labels: Labels, cx: &App) {
    if cfg!(target_os = "macos") {
        cx.set_menus(menus(labels));
    }
}

const APP: &str = "All Media Downloader";

fn menus(labels: Labels) -> Vec<Menu> {
    let line = MenuItem::separator;
    let pick = |now: bool, then: &'static str, otherwise: &'static str| {
        if now { then } else { otherwise }
    };
    vec![
        menu(
            APP,
            vec![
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
                MenuItem::action(
                    pick(labels.resumes, "Resume", "Pause"),
                    keys::ToggleSelected,
                ),
                MenuItem::action("Retry", keys::RetrySelected),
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
                MenuItem::action("Remove from list", keys::RemoveSelected),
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
            ],
        ),
        menu(
            "Help",
            vec![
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
    use super::*;

    fn names(menu: &Menu) -> Vec<String> {
        let items = menu.items.iter().filter_map(|item| match item {
            MenuItem::Action { name, .. } => Some(name.to_string()),
            _ => None,
        });
        items.collect()
    }

    #[test]
    fn the_menus_stand_in_the_systems_order() {
        let menus = menus(Labels::default());
        let titles: Vec<&str> = menus.iter().map(|menu| menu.name.as_ref()).collect();
        assert_eq!(
            titles,
            [APP, "File", "Edit", "View", "Download", "Window", "Help"]
        );
        assert_eq!(
            names(&menus[0]).last().expect("an item"),
            &format!("Quit {APP}")
        );
        assert!(names(&menus[6]).contains(&"Open log".to_owned()));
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
        });
        assert!(paused.contains(&"Resume".to_owned()));
        assert!(paused.contains(&"Resume all".to_owned()));
    }

    /// gpui knows some key names only. Of another it makes the first letter
    /// the item's key: with "enter", a bare E would open the file.
    #[test]
    fn every_key_of_an_item_is_one_the_menu_can_show() {
        let known = ["space", "backspace", "delete", "escape", "up", "down"];
        let bindings = keys::all_bindings();
        for menu in menus(Labels::default()) {
            for item in &menu.items {
                let MenuItem::Action { name, action, .. } = item else {
                    continue;
                };
                let first = bindings
                    .iter()
                    .find(|binding| binding.action().partial_eq(action.as_ref()));
                let Some(first) = first else { continue };
                let key = first.keystrokes()[0].key();
                assert!(
                    key.chars().count() == 1 || known.contains(&key),
                    "{name} would show the first letter of {key:?}"
                );
            }
        }
    }
}
