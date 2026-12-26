//! The menu as data: what it says for a state of the app, and what has to be
//! done to turn one menu into another. Nothing here knows a system's menu.

use crate::event::{LimitChoice, TrayEvent};
use crate::words;

/// The product's name, in full, as the menu and the tooltip write it.
pub(crate) const PRODUCT: &str = "All Media Downloader";

/// The most names under "Recently finished".
const MOST_RECENT: usize = 5;

const KB: u64 = 1024;
const MB: u64 = 1024 * KB;

/// The speeds of the speed-limit menu, in bytes per second.
pub const LIMITS: [u64; 5] = [512 * KB, MB, 2 * MB, 5 * MB, 10 * MB];

/// What the icon and its menu show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    /// How many downloads are transferring.
    pub downloading: usize,
    /// Of all of them together, in bytes per second.
    pub speed: u64,
    /// The next thing to do is "Resume all", not "Pause all".
    pub paused_all: bool,
    /// The speed limit in bytes per second, if there is one.
    pub limit: Option<u64>,
    /// Something failed, or waits for the user. Puts the dot on the icon.
    pub needs_attention: bool,
    /// Finished files, the latest first. The menu has room for five. Give as
    /// many as there are: on macOS an open menu closes when there are fewer
    /// than before.
    pub recent: Vec<Recent>,
}

/// A finished file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    /// The app's own name for it. Comes back in
    /// [`TrayEvent::ShowFile`], and is never shown.
    pub id: String,
    /// The file's name, as it came: the menu makes it fit to be shown.
    pub name: String,
}

/// Which form of the icon is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IconKind {
    /// With the heads on the ranges: something is transferring.
    pub transferring: bool,
    /// With the dot: something needs attention.
    pub attention: bool,
}

impl TrayState {
    pub fn icon(&self) -> IconKind {
        IconKind {
            transferring: self.downloading > 0,
            attention: self.needs_attention,
        }
    }

    /// The menu for this state, in the words of this system.
    pub fn menu(&self) -> Menu {
        self.menu_on(cfg!(target_os = "windows"))
    }

    fn menu_on(&self, windows: bool) -> Menu {
        let pause = if self.paused_all {
            Item::new(ItemId::ResumeAll, "Resume all")
        } else {
            Item::new(ItemId::PauseAll, "Pause all")
        };
        Menu {
            items: vec![
                Item {
                    enabled: false,
                    ..Item::new(ItemId::Status, self.status())
                },
                Item::separator(0),
                Item::new(ItemId::AddFromClipboard, "Add link from clipboard"),
                pause,
                Item::submenu(ItemId::SpeedLimit, "Speed limit", self.limits()),
                Item::separator(1),
                Item::submenu(ItemId::RecentlyFinished, "Recently finished", self.files()),
                Item::separator(2),
                Item::new(ItemId::Open, format!("Open {PRODUCT}")),
                Item::new(ItemId::Settings, "Settings…"),
                Item::new(ItemId::Quit, if windows { "Exit" } else { "Quit" }),
            ],
        }
    }

    /// "2 downloading · 5.38 MB/s". A speed of zero says nothing and is left
    /// out: nothing has arrived yet.
    fn status(&self) -> String {
        match (self.downloading, self.speed) {
            (0, _) => "Nothing downloading".to_owned(),
            (n, 0) => format!("{} downloading", words::count(n)),
            (n, speed) => format!("{} downloading · {}", words::count(n), words::speed(speed)),
        }
    }

    fn limits(&self) -> Vec<Item> {
        // The core counts 0 as no limit.
        let current = match self.limit {
            None | Some(0) => LimitChoice::None,
            Some(limit) if LIMITS.contains(&limit) => LimitChoice::To(limit),
            Some(_) => LimitChoice::Custom,
        };
        let item = |choice, text: String| Item {
            tick: Some(choice == current),
            ..Item::new(ItemId::Limit(choice), text)
        };
        let mut items = vec![item(LimitChoice::None, "No limit".to_owned())];
        items.extend(LIMITS.map(|limit| {
            // Whole numbers, not the three digits of a measured speed.
            let text = if limit < MB {
                format!("{} KB/s", limit / KB)
            } else {
                format!("{} MB/s", limit / MB)
            };
            item(LimitChoice::To(limit), text)
        }));
        items.push(Item::separator(3));
        items.push(item(LimitChoice::Custom, "Custom…".to_owned()));
        items
    }

    fn files(&self) -> Vec<Item> {
        let mut items: Vec<Item> = Vec::with_capacity(MOST_RECENT);
        for file in &self.recent {
            let id = ItemId::Recent(file.id.clone());
            if items.len() < MOST_RECENT && items.iter().all(|item| item.id != id) {
                items.push(Item::new(id, words::name(&file.name)));
            }
        }
        items
    }
}

/// Which item it is. No two items of a menu have the same.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ItemId {
    Status,
    AddFromClipboard,
    PauseAll,
    ResumeAll,
    SpeedLimit,
    Limit(LimitChoice),
    RecentlyFinished,
    /// A finished file, by the app's id for it.
    Recent(String),
    Open,
    Settings,
    Quit,
    /// A line between items, counted through the whole menu.
    Separator(u8),
}

impl ItemId {
    /// What a click on it means. It depends on the item alone and not on the
    /// state of the app, so a click does what the item says, even when the
    /// state changed under the open menu.
    pub(crate) fn event(&self) -> Option<TrayEvent> {
        Some(match self {
            Self::AddFromClipboard => TrayEvent::AddFromClipboard,
            Self::PauseAll => TrayEvent::PauseAll,
            Self::ResumeAll => TrayEvent::ResumeAll,
            Self::Limit(choice) => TrayEvent::SetLimit(*choice),
            Self::Recent(id) => TrayEvent::ShowFile(id.clone()),
            Self::Open => TrayEvent::Open,
            Self::Settings => TrayEvent::Settings,
            Self::Quit => TrayEvent::Quit,
            Self::Status | Self::SpeedLimit | Self::RecentlyFinished | Self::Separator(_) => {
                return None;
            }
        })
    }
}

/// The whole menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Menu {
    pub items: Vec<Item>,
}

/// One line of the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: ItemId,
    /// Empty for a separator.
    pub text: String,
    /// Whether it can be chosen, or opened if it has a submenu.
    pub enabled: bool,
    /// Whether it has a tick. `None` for an item that never has one.
    pub tick: Option<bool>,
    pub submenu: Option<Vec<Item>>,
}

impl Item {
    fn new(id: ItemId, text: impl Into<String>) -> Self {
        Self {
            id,
            text: text.into(),
            enabled: true,
            tick: None,
            submenu: None,
        }
    }

    fn separator(number: u8) -> Self {
        Self {
            enabled: false,
            ..Self::new(ItemId::Separator(number), "")
        }
    }

    /// One with nothing in it cannot be opened.
    fn submenu(id: ItemId, text: &str, items: Vec<Item>) -> Self {
        Self {
            enabled: !items.is_empty(),
            submenu: Some(items),
            ..Self::new(id, text)
        }
    }

    pub fn is_separator(&self) -> bool {
        matches!(self.id, ItemId::Separator(_))
    }
}

/// One change to a menu that is on the screen. The steps of a difference are
/// done in order: the places are those at the time of the step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Text {
        id: ItemId,
        text: String,
    },
    Enable {
        id: ItemId,
        enabled: bool,
    },
    Tick {
        id: ItemId,
        tick: bool,
    },
    /// Take out `item`, which is at `at` in the submenu of `parent`, or in the
    /// menu itself.
    Remove {
        parent: Option<ItemId>,
        at: usize,
        item: Item,
    },
    Insert {
        parent: Option<ItemId>,
        at: usize,
        item: Item,
    },
    /// The line at `at` of "Recently finished" stays, and is for the file of
    /// `item` from now on: its text, and what a click on it means.
    File {
        at: usize,
        item: Item,
    },
}

impl Menu {
    /// The steps that turn this menu into `new`: none for what is the same,
    /// so that an open menu does not flicker or lose its highlight.
    ///
    /// While the list of recent files does not get shorter, nothing is taken
    /// out of a submenu: on macOS that closes the menu, see the README.
    pub(crate) fn steps_to(&self, new: &Menu) -> Vec<Step> {
        let mut steps = Vec::new();
        list_steps(None, &self.items, &new.items, &mut steps);
        steps
    }

    /// Turns the tick of an item, as some systems do by themselves on a click.
    pub(crate) fn toggle(&mut self, id: &ItemId) {
        fn toggle(items: &mut [Item], id: &ItemId) {
            for item in items {
                if let (true, Some(tick)) = (item.id == *id, &mut item.tick) {
                    *tick = !*tick;
                }
                toggle(item.submenu.as_deref_mut().unwrap_or_default(), id);
            }
        }
        toggle(&mut self.items, id);
    }
}

fn list_steps(parent: Option<&ItemId>, old: &[Item], new: &[Item], steps: &mut Vec<Step>) {
    // An item that is there in both but as another kind of thing (with a
    // tick, with a submenu) is another item.
    let same = |a: &Item, b: &Item| {
        a.id == b.id
            && a.tick.is_some() == b.tick.is_some()
            && a.submenu.is_some() == b.submenu.is_some()
    };
    let mut now: Vec<&Item> = old.iter().collect();
    let remove = |now: &mut Vec<&Item>, at: usize, steps: &mut Vec<Step>| {
        let item = now.remove(at).clone();
        steps.push(Step::Remove {
            parent: parent.cloned(),
            at,
            item,
        });
    };
    for at in (0..now.len()).rev() {
        if !new.iter().any(|item| same(item, now[at])) {
            remove(&mut now, at, steps);
        }
    }
    for (at, item) in new.iter().enumerate() {
        match now[at..].iter().position(|old| same(old, item)) {
            Some(0) => item_steps(now[at], item, steps),
            // It moved up: it comes back in its new place.
            Some(ahead) => {
                remove(&mut now, at + ahead, steps);
                now.insert(at, item);
                steps.push(Step::Insert {
                    parent: parent.cloned(),
                    at,
                    item: item.clone(),
                });
            }
            None => {
                now.insert(at, item);
                steps.push(Step::Insert {
                    parent: parent.cloned(),
                    at,
                    item: item.clone(),
                });
            }
        }
    }
}

fn item_steps(old: &Item, new: &Item, steps: &mut Vec<Step>) {
    let id = || new.id.clone();
    if old.text != new.text {
        steps.push(Step::Text {
            id: id(),
            text: new.text.clone(),
        });
    }
    if old.enabled != new.enabled {
        steps.push(Step::Enable {
            id: id(),
            enabled: new.enabled,
        });
    }
    if let (true, Some(tick)) = (old.tick != new.tick, new.tick) {
        steps.push(Step::Tick { id: id(), tick });
    }
    match (&old.submenu, &new.submenu) {
        (Some(old), Some(files)) if new.id == ItemId::RecentlyFinished => {
            file_steps(old, files, steps);
        }
        (Some(old), Some(submenu)) => list_steps(Some(&new.id), old, submenu, steps),
        _ => {}
    }
}

/// The lines of the recent files keep their places and get other files. They
/// come and go only at the end, when there are more or fewer of them.
fn file_steps(old: &[Item], new: &[Item], steps: &mut Vec<Step>) {
    let parent = Some(ItemId::RecentlyFinished);
    for (at, item) in old.iter().enumerate().skip(new.len()).rev() {
        steps.push(Step::Remove {
            parent: parent.clone(),
            at,
            item: item.clone(),
        });
    }
    for (at, item) in new.iter().enumerate() {
        match old.get(at) {
            Some(old) if old == item => {}
            Some(_) => steps.push(Step::File {
                at,
                item: item.clone(),
            }),
            None => steps.push(Step::Insert {
                parent: parent.clone(),
                at,
                item: item.clone(),
            }),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The menu as a person reads it: `(…)` cannot be chosen, `✓` is ticked,
    /// `—` is a line, and a submenu is set in.
    fn read(menu: &Menu) -> String {
        fn lines(items: &[Item], depth: usize, out: &mut Vec<String>) {
            for item in items {
                let text = match (item.is_separator(), item.enabled) {
                    (true, _) => "—".to_owned(),
                    (false, true) => item.text.clone(),
                    (false, false) => format!("({})", item.text),
                };
                let tick = if item.tick == Some(true) { "✓ " } else { "" };
                let more = if item.submenu.is_some() { " ▸" } else { "" };
                out.push(format!("{}{tick}{text}{more}", "  ".repeat(depth)));
                lines(item.submenu.as_deref().unwrap_or_default(), depth + 1, out);
            }
        }
        let mut out = Vec::new();
        lines(&menu.items, 0, &mut out);
        out.join("\n")
    }

    fn files(names: &[&str]) -> Vec<Recent> {
        let file = |name: &&str| Recent {
            id: format!("id of {name}"),
            name: (*name).to_owned(),
        };
        names.iter().map(file).collect()
    }

    /// The menu with its first line, the pause item, the ticked limit, the
    /// head of the recent files and their names put in.
    fn expected(status: &str, pause: &str, ticked: &str, recent: &str, names: &[&str]) -> String {
        let mut lines = vec![
            format!("({status})"),
            "—".into(),
            "Add link from clipboard".into(),
        ];
        lines.extend([pause.to_owned(), "Speed limit ▸".into()]);
        for limit in [
            "No limit",
            "512 KB/s",
            "1 MB/s",
            "2 MB/s",
            "5 MB/s",
            "10 MB/s",
            "—",
            "Custom…",
        ] {
            lines.push(format!(
                "  {}{limit}",
                if limit == ticked { "✓ " } else { "" }
            ));
        }
        lines.extend(["—".to_owned(), recent.to_owned()]);
        lines.extend(names.iter().map(|name| format!("  {name}")));
        lines.extend(["—", "Open All Media Downloader", "Settings…", "Quit"].map(str::to_owned));
        lines.join("\n")
    }

    #[test]
    fn the_menu_reads_as_the_design_says() {
        const NONE: &str = "(Recently finished) ▸";
        const SOME: &str = "Recently finished ▸";
        let five = ["a.mp4", "b.mkv", "c.zip", "d.mp3", "e.iso"];
        let state = TrayState::default;
        let cases = [
            (
                "nothing running",
                state(),
                expected("Nothing downloading", "Pause all", "No limit", NONE, &[]),
            ),
            (
                "two running with a limit",
                TrayState {
                    downloading: 2,
                    speed: 5_641_339,
                    limit: Some(10 * MB),
                    ..state()
                },
                expected(
                    "2 downloading · 5.38 MB/s",
                    "Pause all",
                    "10 MB/s",
                    NONE,
                    &[],
                ),
            ),
            (
                "started, nothing arrived, a limit of the user's own",
                TrayState {
                    downloading: 1204,
                    limit: Some(3 * MB),
                    ..state()
                },
                expected("1,204 downloading", "Pause all", "Custom…", NONE, &[]),
            ),
            (
                "all paused, and a limit of zero is none",
                TrayState {
                    paused_all: true,
                    limit: Some(0),
                    ..state()
                },
                expected("Nothing downloading", "Resume all", "No limit", NONE, &[]),
            ),
            (
                "five recent files",
                TrayState {
                    recent: files(&five),
                    limit: Some(512 * KB),
                    ..state()
                },
                expected("Nothing downloading", "Pause all", "512 KB/s", SOME, &five),
            ),
            (
                "more than five, and one twice",
                TrayState {
                    recent: files(&["a.mp4", "a.mp4", "b.mkv", "c.zip", "d.mp3", "e.iso", "f"]),
                    ..state()
                },
                expected("Nothing downloading", "Pause all", "No limit", SOME, &five),
            ),
            (
                "a hostile name",
                TrayState {
                    recent: files(&["bill\u{202E}fdp.exe\nQuit\u{0}", "\u{200B}"]),
                    ..state()
                },
                expected(
                    "Nothing downloading",
                    "Pause all",
                    "No limit",
                    SOME,
                    &["billfdp.exe Quit", "–"],
                ),
            ),
        ];
        for (what, state, expected) in cases {
            assert_eq!(read(&state.menu_on(false)), expected, "{what}");
        }
    }

    #[test]
    fn windows_says_exit() {
        let text = |windows| {
            let menu = TrayState::default().menu_on(windows);
            menu.items
                .last()
                .map(|item| (item.id.clone(), item.text.clone()))
        };
        assert_eq!(text(true), Some((ItemId::Quit, "Exit".to_owned())));
        assert_eq!(text(false), Some((ItemId::Quit, "Quit".to_owned())));
    }

    #[test]
    fn the_icon_follows_the_state() {
        for (downloading, needs_attention) in [(0, false), (0, true), (3, false), (3, true)] {
            let state = TrayState {
                downloading,
                needs_attention,
                ..TrayState::default()
            };
            let icon = IconKind {
                transferring: downloading > 0,
                attention: needs_attention,
            };
            assert_eq!(state.icon(), icon);
        }
    }

    /// Does the steps, as a system does them. Checks that what is taken out is
    /// what the step says.
    pub(crate) fn follow(menu: &mut Menu, steps: &[Step]) {
        fn find<'a>(items: &'a mut [Item], id: &ItemId) -> Option<&'a mut Item> {
            for item in items {
                if item.id == *id {
                    return Some(item);
                }
                if let Some(found) = find(item.submenu.as_deref_mut().unwrap_or_default(), id) {
                    return Some(found);
                }
            }
            None
        }
        fn list<'a>(menu: &'a mut Menu, parent: &Option<ItemId>) -> &'a mut Vec<Item> {
            match parent {
                None => &mut menu.items,
                Some(id) => find(&mut menu.items, id).unwrap().submenu.as_mut().unwrap(),
            }
        }
        for step in steps {
            match step {
                Step::Text { id, text } => find(&mut menu.items, id).unwrap().text = text.clone(),
                Step::Enable { id, enabled } => {
                    find(&mut menu.items, id).unwrap().enabled = *enabled;
                }
                Step::Tick { id, tick } => {
                    let item = find(&mut menu.items, id).unwrap();
                    assert!(item.tick.is_some(), "a tick on an item without one");
                    item.tick = Some(*tick);
                }
                Step::Remove { parent, at, item } => {
                    assert_eq!(list(menu, parent).remove(*at).id, item.id);
                }
                Step::Insert { parent, at, item } => list(menu, parent).insert(*at, item.clone()),
                Step::File { at, item } => {
                    list(menu, &Some(ItemId::RecentlyFinished))[*at] = item.clone();
                }
            }
        }
    }

    #[test]
    fn every_menu_can_become_every_other() {
        let mut states = vec![TrayState::default()];
        let lists: [&[&str]; 6] = [
            &[],
            &["a"],
            &["a", "b", "c", "d", "e"],
            &["n", "a", "b", "c", "d"],
            &["e", "d", "c", "b", "a"],
            &["x", "c", "y"],
        ];
        for (n, names) in lists.into_iter().enumerate() {
            states.push(TrayState {
                downloading: n,
                speed: n as u64 * 1000,
                paused_all: n % 2 == 1,
                limit: [None, Some(MB), Some(7)][n % 3],
                needs_attention: false,
                recent: files(names),
            });
        }
        for from in &states {
            for to in &states {
                let (from, to) = (from.menu(), to.menu());
                let steps = from.steps_to(&to);
                let mut menu = from.clone();
                follow(&mut menu, &steps);
                assert_eq!(menu, to);
                assert_eq!(steps.is_empty(), from == to);
            }
        }
    }

    #[test]
    fn only_what_changed_is_touched() {
        let before = TrayState {
            downloading: 2,
            speed: 1000,
            recent: files(&["a", "b", "c", "d", "e"]),
            ..TrayState::default()
        };
        let steps = |after: &TrayState| before.menu().steps_to(&after.menu());

        let faster = TrayState {
            speed: 2000,
            ..before.clone()
        };
        let text = "2 downloading · 1.95 KB/s".to_owned();
        assert_eq!(
            steps(&faster),
            [Step::Text {
                id: ItemId::Status,
                text
            }]
        );

        let limited = TrayState {
            limit: Some(MB),
            ..before.clone()
        };
        assert_eq!(
            steps(&limited),
            [
                Step::Tick {
                    id: ItemId::Limit(LimitChoice::None),
                    tick: false
                },
                Step::Tick {
                    id: ItemId::Limit(LimitChoice::To(MB)),
                    tick: true
                },
            ]
        );

        // The dot is on the icon alone.
        let attention = TrayState {
            needs_attention: true,
            ..before.clone()
        };
        assert_eq!(steps(&attention), []);
    }

    /// On macOS, taking a line out of a submenu closes the open menu.
    #[test]
    fn a_line_goes_only_when_there_are_fewer_files() {
        let steps = |old: &[&str], new: &[&str]| {
            let menu = |names| TrayState {
                recent: files(names),
                ..TrayState::default()
            };
            menu(old).menu().steps_to(&menu(new).menu())
        };
        // The place, and `-` for one taken out, `+` for one put in, `=` for
        // one that stays with another file.
        let places = |old: &[&str], new: &[&str]| -> Vec<String> {
            let place = |step: &Step| match step {
                Step::Remove { at, item, .. } => format!("-{at} {}", item.text),
                Step::Insert { at, item, .. } => format!("+{at} {}", item.text),
                Step::File { at, item } => format!("={at} {}", item.text),
                other => panic!("{other:?}"),
            };
            steps(old, new).iter().map(place).collect()
        };
        let five = ["a", "b", "c", "d", "e"];

        // The sixth file, and all that come after it.
        let sixth = ["n", "a", "b", "c", "d", "e"];
        assert_eq!(
            places(&five, &sixth),
            ["=0 n", "=1 a", "=2 b", "=3 c", "=4 d"]
        );
        // One more while there is room.
        assert_eq!(
            places(&["a", "b"], &["n", "a", "b"]),
            ["=0 n", "=1 a", "+2 b"]
        );
        // One that is there already comes first.
        assert_eq!(places(&["a", "b", "c"], &["b", "a", "c"]), ["=0 b", "=1 a"]);
        assert_eq!(places(&five, &five), [""; 0]);
        // Fewer: the last lines go, the last one first.
        assert_eq!(places(&["a", "b", "c"], &["b"]), ["-2 c", "-1 b", "=0 b"]);

        // Another file of the same name is another file.
        let state = |id: &str| TrayState {
            recent: vec![Recent {
                id: id.to_owned(),
                name: "a".to_owned(),
            }],
            ..TrayState::default()
        };
        assert!(matches!(
            &state("1").menu().steps_to(&state("2").menu())[..],
            [Step::File { at: 0, item }] if item.id == ItemId::Recent("2".to_owned())
        ));
    }

    #[test]
    fn a_click_that_ticks_by_itself_is_put_right() {
        let wanted = TrayState {
            limit: Some(MB),
            ..TrayState::default()
        }
        .menu();
        let mut shown = wanted.clone();
        // The ticked item is clicked again, and the system takes its tick away.
        shown.toggle(&ItemId::Limit(LimitChoice::To(MB)));
        let tick = Step::Tick {
            id: ItemId::Limit(LimitChoice::To(MB)),
            tick: true,
        };
        assert_eq!(shown.steps_to(&wanted), [tick]);
        // An item without a tick has none to turn.
        shown = wanted.clone();
        shown.toggle(&ItemId::Quit);
        assert_eq!(shown, wanted);
    }
}
