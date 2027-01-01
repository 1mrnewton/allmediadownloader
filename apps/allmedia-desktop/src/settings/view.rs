//! The window itself: the sections, the changes that go out to its owner and
//! the answers that come back.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use allmedia_core::{
    Settings, TakenPort, category_folder,
    settings::{Category, Change, Field as Setting, Limit, RatioLimit, TimeLimit, read_command},
};
use gpui::{
    AnyElement, App, Bounds, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, KeyDownEvent, PathPromptOptions, Render, ScrollHandle, SharedString,
    Stateful, Subscription, Task, TitlebarOptions, Window, WindowBackgroundAppearance,
    WindowBounds, WindowOptions, div, point, prelude::*, px, size,
};

use super::{
    category_table::CategoryTable,
    cookie_table::CookieTable,
    dialog::CategoryDialog,
    extension::ExtensionRow,
    ffmpeg::Ffmpeg,
    licences::Licences,
    parts::ReturnHeld,
    reveal::Reveal,
    schedule::Schedule,
    values::{
        CONNECTIONS, ChangeId, DOWNLOADS_AT_ONCE, Numbers, PORTS, RATIO, Row, SEED_MINUTES, SPEED,
        Then, UPLOAD_SLOTS, Wishes, another_port,
    },
    words::{Choices, LANGUAGES},
};
use crate::{
    browsers::{self, Panel},
    cookies::Cookies,
    paths::SaveFolder,
    theme::{
        BORDER, FeaturesExt, NAV_ITEM_H, NAV_MARKER, NUMBER_FIELD_W, R_BAR, R_MD, Ring,
        SETTINGS_CONTENT_W, SETTINGS_DEFAULT, SETTINGS_MIN, SETTINGS_NAV_W, SIDEBAR_TOP,
        SIDEBAR_TOP_MAC, SP_8, SP_12, SP_16, SP_24, TEXT_LG, TEXT_MD, TEXT_MD_STRONG,
        TRAFFIC_LIGHTS, TextExt, Theme, features_ui, focus_ring,
    },
    ui::{
        Dialog, Field, FieldEvent, FieldLook, Scrollbar, Select, Selected, icon, is_keyboard_nav,
        is_press, keyboard_root, shows_ring,
    },
};

/// The window as it opens. The id of the app is still to be added.
pub(crate) fn window_options(cx: &App) -> WindowOptions {
    let (width, height) = SETTINGS_DEFAULT;
    let (min_width, min_height) = SETTINGS_MIN;
    let (lights_x, lights_y) = TRAFFIC_LIGHTS;
    let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(min_width), px(min_height))),
        // As the main window: on macOS the buttons sit over the nav.
        titlebar: Some(TitlebarOptions {
            title: Some("Settings".into()),
            appears_transparent: cfg!(target_os = "macos"),
            traffic_light_position: Some(point(px(lights_x), px(lights_y))),
        }),
        window_background: WindowBackgroundAppearance::Opaque,
        ..Default::default()
    }
}

/// A section of the window. Its rows stand in groups with a line between
/// them.
struct Section {
    name: &'static str,
    icon: &'static str,
    groups: &'static [&'static [Row]],
}

/// The sections in their order. One more is one more entry here, and what
/// draws its rows in `rows.rs`.
const SECTIONS: &[Section] = &[
    Section {
        name: "General",
        icon: "settings",
        groups: &[
            &[Row::Theme, Row::Density, Row::ReduceMotion],
            &[Row::OnClose],
            &[Row::Notify, Row::WatchClipboard],
        ],
    },
    Section {
        name: "Downloads",
        icon: "download",
        groups: &[
            &[Row::SaveTo, Row::DownloadsAtOnce, Row::Connections],
            &[Row::WhenDone, Row::WhenAllDone, Row::ThenRun],
        ],
    },
    Section {
        name: "Speed",
        icon: "limit",
        groups: &[&[Row::LimitDownload, Row::LimitUpload]],
    },
    Section {
        name: "Media",
        icon: "video",
        groups: &[
            &[Row::AskQuality, Row::DefaultQuality, Row::Subtitles],
            &[Row::Ffmpeg],
        ],
    },
    Section {
        name: "Browser",
        icon: "link",
        groups: &[&[Row::Extension], &[Row::Cookies]],
    },
    Section {
        name: "Torrents",
        icon: "torrent",
        groups: &[
            &[Row::TorrentPort],
            &[Row::SeedRatio, Row::SeedTime, Row::UploadSlots],
            &[Row::FindPeers],
        ],
    },
    Section {
        name: "Schedule",
        icon: "schedule",
        groups: &[&[Row::Scheduled, Row::Times]],
    },
    Section {
        name: "Categories",
        icon: "folder",
        groups: &[&[Row::Categories]],
    },
    Section {
        name: "About",
        icon: "info",
        groups: &[
            &[Row::Version, Row::CheckUpdates],
            &[Row::Data, Row::Licences],
        ],
    },
];

/// What the window shows and does not set.
#[derive(Clone, Debug)]
pub(crate) struct Facts {
    pub(crate) version: SharedString,
    pub(crate) update: Update,
    pub(crate) ffmpeg: Ffmpeg,
    /// The port of the settings that torrents could not have in this run.
    pub(crate) taken_port: Option<TakenPort>,
}

/// What is known of a newer version (§5.23).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Update {
    /// The system's package manager updates the app. Nothing is shown.
    BySystem,
    NotChecked,
    /// `checked` is when: "today 14:02".
    UpToDate {
        checked: SharedString,
    },
    Checking,
    Available {
        version: SharedString,
    },
    /// There is one, and this copy of the app can't put it in place.
    ByHand {
        version: SharedString,
    },
    Downloading {
        version: SharedString,
        percent: u8,
    },
    Ready {
        version: SharedString,
        /// It is about to be installed.
        is_busy: bool,
    },
    /// The look, or the download. `ready` is a version that can be installed all
    /// the same.
    Failed {
        ready: Option<SharedString>,
    },
}

impl Update {
    /// What About says beside the version.
    pub(crate) fn text(&self) -> Option<String> {
        Some(match self {
            Self::BySystem | Self::NotChecked => return None,
            Self::UpToDate { checked } => format!("Up to date · checked {checked}"),
            Self::Checking => "Checking…".to_owned(),
            Self::Available { version } | Self::ByHand { version } => {
                format!("Version {version} is available.")
            }
            Self::Downloading { version, percent } => {
                format!("Downloading version {version} · {percent}%")
            }
            Self::Ready { version, .. } => format!("Version {version} is ready."),
            Self::Failed { .. } => "Couldn’t check for updates. Try again later.".to_owned(),
        })
    }

    /// What About says below that, as if it were the only thing.
    pub(crate) fn below(&self) -> Option<Self> {
        match self {
            Self::Failed { ready } => ready.clone().map(|version| Self::Ready {
                version,
                is_busy: false,
            }),
            _ => None,
        }
    }
}

/// What the window tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SettingsEvent {
    /// The user wants a setting to have a new value. It has the old one until
    /// this is answered with [`SettingsView::confirm`], and keeps it after
    /// [`SettingsView::refuse`].
    Changed {
        id: ChangeId,
        change: Change,
    },
    CheckForUpdates,
    DownloadUpdate,
    OpenReleasePage,
    Restart,
    /// The user may have installed one since the last look.
    LookForFfmpeg,
    OpenDataFolder,
    OpenCrashReports,
}

/// What a path is wanted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathKind {
    Folder,
    Program,
    /// A `cookies.txt`.
    Cookies,
}

/// The change to this download folder. The system's own is not written down, so
/// that it is found where the system has it.
pub(crate) fn save_to(folder: PathBuf, downloads: &Path) -> Change {
    Change::SaveTo(Some(folder).filter(|folder| folder != downloads))
}

/// Asks the user for a path. `None` when they choose nothing.
pub(crate) type PickPath = Rc<dyn Fn(PathKind, &mut Window, &mut App) -> Task<Option<PathBuf>>>;

/// The system's own picker.
pub(crate) fn system_picker() -> PickPath {
    Rc::new(|kind, _, cx| {
        let folder = kind == PathKind::Folder;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |_| picked.await.ok()?.ok()??.pop())
    })
}

/// What the window needs besides the values.
pub(crate) struct Options {
    pub(crate) font: &'static str,
    pub(crate) downloads: SaveFolder,
    /// Rows whose setting nobody acts on yet. A section without a row left is
    /// not in the nav.
    pub(crate) hidden: Vec<Row>,
    /// The browsers and their extension. Without it there is no row of them.
    pub(crate) browsers: Option<browsers::Setup>,
    /// The saved cookies. Without them there is no table of them.
    pub(crate) cookies: Option<Entity<Cookies>>,
    /// Why the system shows no notifications of the app, if it is known to
    /// show none.
    pub(crate) no_notifications: Option<SharedString>,
    pub(crate) pick_path: PickPath,
}

/// A dialog over the window.
pub(super) enum Over {
    Category(Entity<CategoryDialog>),
    Question(Entity<Dialog>),
    Licences(Entity<Licences>),
    Browser(Entity<Panel>),
}

impl Over {
    fn view(&self) -> AnyElement {
        match self {
            Self::Category(dialog) => dialog.clone().into_any_element(),
            Self::Question(dialog) => dialog.clone().into_any_element(),
            Self::Licences(licences) => licences.clone().into_any_element(),
            Self::Browser(panel) => panel.clone().into_any_element(),
        }
    }
}

pub(crate) struct SettingsView {
    /// What counts, as far as the window has been told.
    pub(super) values: Settings,
    /// What the user wants besides that.
    wishes: Wishes,
    downloads: SaveFolder,
    pub(super) facts: Facts,
    pub(super) no_notifications: Option<SharedString>,
    pub(super) pick_path: PickPath,
    font: &'static str,
    hidden: Vec<Row>,
    /// Why the last change of a row was refused. A field says it itself.
    refused: HashMap<Row, SharedString>,
    /// Holds the focus while no control has it.
    root: FocusHandle,
    nav: FocusHandle,
    /// The section on show, and where the ring is in the nav.
    section: usize,
    nav_at: usize,
    fields: HashMap<Row, Entity<Field>>,
    selects: HashMap<Row, (Entity<Select>, Subscription)>,
    pub(super) schedule: Schedule,
    pub(super) categories: CategoryTable,
    pub(super) extension: Option<ExtensionRow>,
    pub(super) cookies: Option<CookieTable>,
    pub(super) is_picking: bool,
    /// The line that installs ffmpeg has just been copied.
    pub(super) is_line_copied: bool,
    pub(super) return_held: ReturnHeld,
    pub(super) over: Option<(Over, Vec<Subscription>)>,
    scroll: ScrollHandle,
    scrollbar: Entity<Scrollbar>,
    pub(super) reveal: Reveal,
}

/// Whether the number of a row counts, if a checkbox says so.
fn is_on(settings: &Settings, row: Row) -> Option<bool> {
    match row {
        Row::LimitDownload => Some(settings.limit_download.on),
        Row::LimitUpload => Some(settings.limit_upload.on),
        Row::SeedRatio => Some(settings.seed_ratio.on),
        Row::SeedTime => Some(settings.seed_time.on),
        _ => None,
    }
}

/// The change that has the number of such a row count, or not.
fn switched(settings: &Settings, row: Row, on: bool) -> Option<Change> {
    Some(match row {
        Row::LimitDownload => Change::LimitDownload(Limit {
            on,
            ..settings.limit_download
        }),
        Row::LimitUpload => Change::LimitUpload(Limit {
            on,
            ..settings.limit_upload
        }),
        Row::SeedRatio => Change::SeedRatio(RatioLimit {
            on,
            ..settings.seed_ratio
        }),
        Row::SeedTime => Change::SeedTime(TimeLimit {
            on,
            ..settings.seed_time
        }),
        _ => return None,
    })
}

/// Which numbers a row takes, if it has one, and the number itself. Only the
/// port can be without one, until the first torrent.
fn number_of(settings: &Settings, row: Row) -> Option<(Numbers, Option<u32>)> {
    let (numbers, number) = match row {
        Row::DownloadsAtOnce => (DOWNLOADS_AT_ONCE, settings.downloads_at_once),
        Row::Connections => (CONNECTIONS, settings.connections),
        Row::LimitDownload => (SPEED, settings.limit_download.kbs),
        Row::LimitUpload => (SPEED, settings.limit_upload.kbs),
        Row::TorrentPort => return Some((PORTS, settings.torrent_port.map(u32::from))),
        Row::SeedRatio => (RATIO, settings.seed_ratio.tenths),
        Row::SeedTime => (SEED_MINUTES, settings.seed_time.minutes),
        Row::UploadSlots => (UPLOAD_SLOTS, settings.upload_slots),
        _ => return None,
    };
    Some((numbers, Some(number)))
}

/// What the field of a row says, if it has one.
fn text_of(settings: &Settings, row: Row) -> Option<String> {
    let number = number_of(settings, row).map(|(numbers, number)| match number {
        Some(number) => numbers.shown(number),
        None => String::new(),
    });
    number.or_else(|| (row == Row::ThenRun).then(|| settings.then_run.clone()))
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.root.clone()
    }
}

impl SettingsView {
    pub(crate) fn new(
        values: Settings,
        facts: Facts,
        options: Options,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // A window behind another shows no focus and a grey marker.
        cx.observe_window_activation(window, |view, _, cx| {
            view.return_held.forget();
            cx.notify();
        })
        .detach();
        let root = cx.focus_handle();
        window.focus(&root);
        let scroll = ScrollHandle::new();
        let mut view = Self {
            values,
            wishes: Wishes::default(),
            downloads: options.downloads,
            facts,
            no_notifications: options.no_notifications,
            pick_path: options.pick_path,
            font: options.font,
            hidden: options.hidden,
            refused: HashMap::new(),
            root,
            nav: cx.focus_handle(),
            section: 0,
            nav_at: 0,
            fields: HashMap::new(),
            selects: HashMap::new(),
            schedule: Schedule::new(cx),
            categories: CategoryTable::new(cx),
            extension: options.browsers.map(|setup| ExtensionRow::new(setup, cx)),
            cookies: options
                .cookies
                .map(|saved| CookieTable::new(saved, window, cx)),
            is_picking: false,
            is_line_copied: false,
            return_held: ReturnHeld::default(),
            over: None,
            scrollbar: cx.new(|_| Scrollbar::new(scroll.clone())),
            scroll,
            reveal: Reveal::default(),
        };
        let first = view.shown_sections().next().unwrap_or(0);
        (view.section, view.nav_at) = (first, first);
        view.make_fields(window, cx);
        for row in [
            Row::OnClose,
            Row::WhenDone,
            Row::WhenAllDone,
            Row::AskQuality,
            Row::DefaultQuality,
            Row::Subtitles,
        ] {
            view.make_select(row, window, cx);
        }
        view.sync_times(window, cx);
        view
    }

    // ---- for the owner ----------------------------------------------------------

    /// The settings that count now, whoever changed them: this window, the
    /// meter's menu, another one. What is just being typed stays.
    pub(crate) fn set(&mut self, now: &Settings, window: &mut Window, cx: &mut Context<Self>) {
        let is_new = |field: &&Setting| now.get(**field) != self.values.get(**field);
        let changed: Vec<_> = Setting::ALL.iter().filter(is_new).copied().collect();
        self.values = now.clone();
        for row in changed.into_iter().map(Row::of) {
            self.refused.remove(&row);
            self.sync_answered(row, window, cx);
        }
        cx.notify();
    }

    /// The change has been made, and these are the settings now.
    pub(crate) fn confirm(
        &mut self,
        id: ChangeId,
        now: &Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set(now, window, cx);
        let Some(wish) = self.wishes.take(id) else {
            return;
        };
        self.sync_answered(wish.row(), window, cx);
        if let Some(then) = wish.then {
            then(self, window, cx);
        }
    }

    pub(crate) fn set_facts(&mut self, facts: Facts, cx: &mut Context<Self>) {
        self.facts = facts;
        self.is_line_copied = false;
        cx.notify();
    }

    /// The change can't be made, for this reason, which is one sentence. The
    /// answer may come late: if the user wants something else in the same row
    /// by now, only that counts, and what they are typing stays.
    pub(crate) fn refuse(
        &mut self,
        id: ChangeId,
        reason: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(wish) = self.wishes.take(id) else {
            return;
        };
        let (row, reason) = (wish.row(), reason.into());
        if self.wishes.has(row) {
            return;
        }
        self.sync_behind(row, window, cx);
        match self.fields.get(&row) {
            Some(field) => field.update(cx, |field, cx| field.set_error(reason, cx)),
            None => {
                self.refused.insert(row, reason);
            }
        }
        cx.notify();
    }

    /// Goes to the section that has this row: the format sheet leads to
    /// ffmpeg, the banner of an update to the version.
    pub(crate) fn show(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let has_it = |ix: &usize| {
            let mut rows = SECTIONS[*ix].groups.iter().copied().flatten();
            rows.any(|one| *one == row)
        };
        let section = self.shown_sections().find(has_it);
        if let Some(ix) = section {
            self.show_section(ix, window, cx);
        }
    }

    /// Takes what is typed as if its field had been left. For the owner to
    /// call before the window closes.
    pub(crate) fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for row in self.fields.keys().copied().collect::<Vec<_>>() {
            self.read_field(row, window, cx);
        }
        self.settle_times(window, cx);
    }

    // ---- changes ----------------------------------------------------------------

    /// The settings with everything that the user wants. The next change is
    /// one to these: the answer to the last may still be on its way.
    pub(super) fn wanted(&self) -> Settings {
        let mut wanted = self.values.clone();
        for change in self.wishes.changes() {
            // One that no setting can have will be refused.
            let _ = wanted.apply(change.clone());
        }
        wanted
    }

    /// The download folder.
    pub(crate) fn save_to(&self) -> &Path {
        self.downloads.folder(&self.values)
    }

    /// Where the files of a category go in this run.
    pub(super) fn folder_of(&self, category: &Category) -> PathBuf {
        category_folder(category, self.save_to(), self.downloads.given.as_deref())
    }

    /// Whether the environment names the download folder. What is chosen here
    /// does not count then.
    pub(super) fn is_folder_given(&self) -> bool {
        self.downloads.given.is_some()
    }

    /// The user sets something.
    pub(super) fn change(&mut self, change: Change, cx: &mut Context<Self>) {
        self.wish(change, None, cx);
    }

    /// The same, and does `then` once it has been made.
    pub(super) fn change_then(
        &mut self,
        change: Change,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.wish(change, Some(Box::new(then)), cx);
    }

    fn wish(&mut self, change: Change, then: Option<Then>, cx: &mut Context<Self>) {
        let field = change.field();
        if self.wanted().get(field) == change {
            return;
        }
        let row = Row::of(field);
        self.refused.remove(&row);
        let id = self.wishes.add(change.clone(), then);
        // It has taken the choice, which does not count yet.
        self.sync_select(row, cx);
        cx.emit(SettingsEvent::Changed { id, change });
        cx.notify();
    }

    /// Makes the controls of a row show its value, unless the user wants
    /// another one by now, which has no answer yet.
    fn sync_answered(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        if !self.wishes.has(row) {
            self.sync_behind(row, window, cx);
        }
    }

    /// Makes the controls of a row show its value.
    fn sync(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_field(row, window, cx);
        self.sync_select(row, cx);
        match row {
            Row::Scheduled | Row::Times => self.sync_times(window, cx),
            Row::Categories => self.sync_categories(),
            _ => {}
        }
    }

    /// As [`Self::sync`], but what the user is typing stays.
    fn sync_behind(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let is_on = self.is_on(row) != Some(false);
        if let (Some(text), Some(field)) = (self.field_text(row), self.fields.get(&row))
            && is_on
            && field.update(cx, |field, cx| field.settle_behind(&text, window, cx))
        {
            return;
        }
        if row == Row::Times {
            self.settle_times_behind(window, cx);
        }
        self.sync(row, window, cx);
    }

    // ---- fields -----------------------------------------------------------------

    fn make_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let number = |unit| FieldLook {
            width: Some(NUMBER_FIELD_W),
            unit,
            steps: true,
            data: false,
        };
        let command = FieldLook {
            data: true,
            ..FieldLook::default()
        };
        for (row, name, look, placeholder) in [
            (Row::DownloadsAtOnce, "at once", number(None), ""),
            (Row::Connections, "connections", number(None), ""),
            (Row::ThenRun, "then run", command, "A command (optional)"),
            (
                Row::LimitDownload,
                "download limit",
                number(Some("KB/s")),
                "",
            ),
            (Row::LimitUpload, "upload limit", number(Some("KB/s")), ""),
            (Row::TorrentPort, "port", number(None), "Any"),
            (Row::SeedRatio, "ratio", number(None), ""),
            (Row::SeedTime, "seed time", number(Some("min")), ""),
            (Row::UploadSlots, "upload slots", number(None), ""),
        ] {
            let field = cx.new(|cx| Field::new(name, look, placeholder, "", window, cx));
            cx.subscribe_in(
                &field,
                window,
                move |view, _, event, window, cx| match *event {
                    FieldEvent::Left | FieldEvent::Entered => view.read_field(row, window, cx),
                    FieldEvent::Step { up, big } => view.step_field(row, up, big, window, cx),
                },
            )
            .detach();
            self.fields.insert(row, field);
            self.sync_field(row, window, cx);
        }
    }

    pub(super) fn field(&self, row: Row) -> &Entity<Field> {
        &self.fields[&row]
    }

    /// The text of the value of a row that has a field.
    fn field_text(&self, row: Row) -> Option<String> {
        text_of(&self.values, row)
    }

    /// The text as the app writes it, of what the user wants. It stands in the
    /// field as if they had typed it like that.
    fn write_wanted(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(text), Some(field)) = (text_of(&self.wanted(), row), self.fields.get(&row)) {
            field.update(cx, |field, cx| field.set_text(&text, window, cx));
        }
    }

    fn sync_field(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(text), Some(field)) = (self.field_text(row), self.fields.get(&row)) else {
            return;
        };
        let disabled = self.is_on(row) == Some(false);
        field.update(cx, |field, cx| {
            field.set_text(&text, window, cx);
            field.set_disabled(disabled, cx);
        });
    }

    /// Whether the number of a row counts, if a checkbox says so.
    pub(super) fn is_on(&self, row: Row) -> Option<bool> {
        is_on(&self.values, row)
    }

    /// The checkbox of such a row was pressed.
    pub(super) fn switch(
        &mut self,
        row: Row,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What is still being typed is the number to go on with.
        self.read_field(row, window, cx);
        if let Some(change) = switched(&self.wanted(), row, on) {
            self.change(change, cx);
        }
    }

    /// Another port for torrents than the one of now, and than one that could
    /// not be had.
    pub(super) fn pick_port(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let taken = self.facts.taken_port.map(|taken| taken.wanted);
        let not: Vec<_> = self
            .wanted()
            .torrent_port
            .into_iter()
            .chain(taken)
            .collect();
        self.change_number(Row::TorrentPort, another_port(&not).into(), window, cx);
    }

    fn change_number(
        &mut self,
        row: Row,
        number: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let wanted = self.wanted();
        let change = match row {
            Row::DownloadsAtOnce => Change::DownloadsAtOnce(number),
            Row::Connections => Change::Connections(number),
            Row::LimitDownload => Change::LimitDownload(Limit {
                kbs: number,
                ..wanted.limit_download
            }),
            Row::LimitUpload => Change::LimitUpload(Limit {
                kbs: number,
                ..wanted.limit_upload
            }),
            // Its field takes no other numbers.
            Row::TorrentPort => Change::TorrentPort(number.try_into().ok()),
            Row::SeedRatio => Change::SeedRatio(RatioLimit {
                tenths: number,
                ..wanted.seed_ratio
            }),
            Row::SeedTime => Change::SeedTime(TimeLimit {
                minutes: number,
                ..wanted.seed_time
            }),
            Row::UploadSlots => Change::UploadSlots(number),
            _ => return,
        };
        self.change(change, cx);
        // Also when it was the same number.
        self.write_wanted(row, window, cx);
    }

    /// The user is done with a field. What is wrong stays in it, with the
    /// reason, and the value that was there before stays in force.
    pub(super) fn read_field(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.fields[&row].clone();
        if !field.read(cx).is_edited(cx) {
            return;
        }
        let text = field.read(cx).text(cx).to_owned();
        let Some((numbers, _)) = number_of(&self.values, row) else {
            if let Err(wrong) = read_command(&text) {
                field.update(cx, |field, cx| field.set_error(wrong, cx));
                return;
            }
            self.change(Change::ThenRun(text.trim().to_owned()), cx);
            self.write_wanted(row, window, cx);
            return;
        };
        match numbers.read(&text) {
            Ok(number) => self.change_number(row, number, window, cx),
            Err(wrong) => field.update(cx, |field, cx| field.set_error(wrong, cx)),
        }
    }

    /// One step on from what the field says, or from the value in force when
    /// that makes no sense.
    fn step_field(
        &mut self,
        row: Row,
        up: bool,
        big: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((numbers, number)) = number_of(&self.wanted(), row) {
            let typed = numbers.read(self.fields[&row].read(cx).text(cx));
            let from = typed.ok().or(number).unwrap_or(numbers.least);
            let to = numbers.step(from, up, big);
            self.change_number(row, to, window, cx);
        }
    }

    // ---- selects ----------------------------------------------------------------

    pub(super) fn select(&self, row: Row) -> &Entity<Select> {
        &self.selects[&row].0
    }

    /// The names a select offers, and the place of the value among them.
    fn options(&self, row: Row) -> Option<(Vec<SharedString>, usize)> {
        fn of<T: Choices>(value: &T) -> Option<(Vec<SharedString>, usize)> {
            let (mut names, place) = (T::labels(), value.place());
            if place == names.len() {
                // One that is not offered. It is shown as it is.
                names.push(value.label());
            }
            Some((names, place))
        }
        match row {
            Row::OnClose => of(&self.values.on_close),
            Row::WhenDone => of(&self.values.when_done),
            Row::WhenAllDone => of(&self.values.when_all_done),
            Row::AskQuality => of(&self.values.ask_quality),
            Row::DefaultQuality => of(&self.values.default_quality),
            Row::Subtitles => {
                let names = LANGUAGES.iter().map(|(_, name)| (*name).into());
                let mut names: Vec<_> = std::iter::once("None".into()).chain(names).collect();
                let place = match &self.values.subtitles {
                    None => 0,
                    Some(tag) => match LANGUAGES.iter().position(|(code, _)| code == tag) {
                        Some(place) => place + 1,
                        // One this list does not know. It is offered as it is.
                        None => {
                            names.push(tag.clone().into());
                            names.len() - 1
                        }
                    },
                };
                Some((names, place))
            }
            _ => None,
        }
    }

    /// The change that choosing the option at `ix` makes.
    fn chosen(&self, row: Row, ix: usize) -> Option<Change> {
        fn at<T: Choices>(ix: usize) -> Option<T> {
            T::ALL.get(ix).cloned()
        }
        Some(match row {
            Row::OnClose => Change::OnClose(at(ix)?),
            Row::WhenDone => Change::WhenDone(at(ix)?),
            Row::WhenAllDone => Change::WhenAllDone(at(ix)?),
            Row::AskQuality => Change::AskQuality(at(ix)?),
            Row::DefaultQuality => Change::DefaultQuality(at(ix)?),
            Row::Subtitles => match ix.checked_sub(1) {
                None => Change::Subtitles(None),
                Some(ix) => {
                    let (code, _) = LANGUAGES.get(ix)?;
                    Change::Subtitles(Some((*code).to_owned()))
                }
            },
            _ => return None,
        })
    }

    fn make_select(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let Some((names, place)) = self.options(row) else {
            return;
        };
        let select = cx.new(|cx| Select::new(names, place, cx));
        let heard = cx.subscribe_in(&select, window, move |view, _, chosen: &Selected, _, cx| {
            if let Some(change) = view.chosen(row, chosen.0) {
                view.change(change, cx);
            }
        });
        self.selects.insert(row, (select, heard));
    }

    fn sync_select(&mut self, row: Row, cx: &mut Context<Self>) {
        if let (Some((select, _)), Some((names, place))) =
            (self.selects.get(&row), self.options(row))
        {
            select.update(cx, |select, cx| select.show(names, place, cx));
        }
    }

    // ---- dialogs ----------------------------------------------------------------

    /// Shows a dialog until it is done. `heard` listens to its answer.
    pub(super) fn show_over<T>(
        &mut self,
        view: &Entity<T>,
        over: Over,
        mut heard: Vec<Subscription>,
        cx: &mut Context<Self>,
    ) where
        T: EventEmitter<DismissEvent>,
    {
        heard.push(cx.subscribe(view, |view, _, _: &DismissEvent, cx| {
            view.over = None;
            cx.notify();
        }));
        self.over = Some((over, heard));
        cx.notify();
    }

    pub(super) fn show_licences(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let licences = cx.new(|cx| Licences::open(window, cx));
        self.show_over(&licences, Over::Licences(licences.clone()), Vec::new(), cx);
    }

    /// Asks for a path and makes the change that comes of it. While the
    /// system's picker is open there is no second one.
    pub(super) fn choose_path(
        &mut self,
        kind: PathKind,
        change: fn(PathBuf) -> Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let other = self.cookies.as_ref();
        if self.is_picking || other.is_some_and(|cookies| cookies.is_picking(cx)) {
            return;
        }
        self.is_picking = true;
        let picked = (self.pick_path.clone())(kind, window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let picked = picked.await;
            // The window may be gone by now.
            let _ = view.update_in(cx, |view, _, cx| {
                view.is_picking = false;
                if let Some(path) = picked {
                    let change = match change(path) {
                        Change::SaveTo(Some(folder)) => save_to(folder, &view.downloads.system),
                        change => change,
                    };
                    view.change(change, cx);
                }
            });
        })
        .detach();
    }

    // ---- sections ---------------------------------------------------------------

    pub(super) fn is_shown(&self, row: Row) -> bool {
        // Where the system updates the app, there is nothing to look for.
        let is_moot = row == Row::CheckUpdates && self.facts.update == Update::BySystem;
        let is_there = match row {
            Row::Extension => self.extension.is_some(),
            Row::Cookies => self.cookies.is_some(),
            _ => true,
        };
        !is_moot && is_there && !self.hidden.contains(&row)
    }

    fn shown_sections(&self) -> impl Iterator<Item = usize> {
        SECTIONS
            .iter()
            .enumerate()
            .filter(|(_, section)| {
                let mut rows = section.groups.iter().copied().flatten();
                rows.any(|row| self.is_shown(*row))
            })
            .map(|(ix, _)| ix)
    }

    /// The rows of the section on show, group by group.
    pub(crate) fn shown_groups(&self) -> Vec<Vec<Row>> {
        let groups = SECTIONS[self.section].groups.iter();
        groups
            .map(|group| {
                let rows = group.iter().copied();
                rows.filter(|row| self.is_shown(*row)).collect()
            })
            .filter(|rows: &Vec<_>| !rows.is_empty())
            .collect()
    }

    /// Goes to a section. What was typed in the last one and is wrong is not
    /// kept.
    fn show_section(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.nav_at = ix;
        cx.notify();
        if self.section == ix {
            return;
        }
        // The press that led here may have come before the field was told.
        self.settle(window, cx);
        self.section = ix;
        self.refused.clear();
        self.is_line_copied = false;
        for row in self.fields.keys().copied().collect::<Vec<_>>() {
            if !self.wishes.has(row) {
                self.sync_field(row, window, cx);
            }
        }
        self.reset_times(window, cx);
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    /// Up and Down move the ring through the nav; Return or Space goes to the
    /// section under it.
    fn on_nav_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if stroke.modifiers.modified() {
            return;
        }
        let shown: Vec<_> = self.shown_sections().collect();
        let at = shown.iter().position(|ix| *ix == self.nav_at).unwrap_or(0);
        let to = match stroke.key.as_str() {
            "up" => at.checked_sub(1),
            "down" => Some(at + 1),
            _ if is_press(stroke) => {
                cx.stop_propagation();
                self.show_section(self.nav_at, window, cx);
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        if let Some(to) = to.and_then(|to| shown.get(to)) {
            self.nav_at = *to;
            cx.notify();
        }
    }

    // ---- drawing ----------------------------------------------------------------

    fn nav(&mut self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.nav.is_focused(window);
        if !focused {
            // The ring comes back where the section is.
            self.nav_at = self.section;
        }
        let ring = shows_ring(&self.nav, window, cx).then_some(self.nav_at);
        let items: Vec<_> = self
            .shown_sections()
            .map(|ix| self.nav_item(ix, ring == Some(ix), t, window, cx))
            .collect();
        // On macOS the window's buttons sit in the nav's top corner.
        let top = if cfg!(target_os = "macos") {
            SIDEBAR_TOP_MAC
        } else {
            SIDEBAR_TOP
        };
        div()
            .id("nav")
            .debug_selector(|| "nav".into())
            .track_focus(&self.nav.clone().tab_stop(true))
            .on_key_down(cx.listener(Self::on_nav_key))
            .flex()
            .flex_col()
            .flex_none()
            .w(px(SETTINGS_NAV_W))
            .h_full()
            .pt(px(top))
            .bg(t.bg_chrome)
            .border_r(px(BORDER))
            .border_color(t.border_hairline)
            .children(items)
    }

    fn nav_item(
        &self,
        ix: usize,
        ringed: bool,
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        const ITEM: &str = "nav-item";
        let Section {
            name, icon: glyph, ..
        } = SECTIONS[ix];
        let selected = self.section == ix;
        let (hover, pressed, primary) = (t.fill_hover, t.fill_pressed, t.text_primary);
        let look = |ink| {
            div()
                .flex()
                .items_center()
                .gap(px(SP_8))
                .text_color(ink)
                .child(icon(glyph, ink))
                .child(name)
        };
        let item = div()
            .id(name)
            .debug_selector(move || format!("nav {name}"))
            .group(ITEM)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h(px(NAV_ITEM_H))
            .mx(px(SP_8))
            .px(px(SP_8))
            .rounded(px(R_MD))
            .on_click(cx.listener(move |view, _, window, cx| view.show_section(ix, window, cx)));
        let item = if selected {
            let marker = if window.is_window_active() {
                t.accent
            } else {
                t.border_strong
            };
            let (width, height) = NAV_MARKER;
            item.bg(pressed)
                .text(TEXT_MD_STRONG)
                .child(look(primary))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px((NAV_ITEM_H - height) / 2.))
                        .w(px(width))
                        .h(px(height))
                        .rounded(px(R_BAR))
                        .bg(marker),
                )
        } else {
            // A text takes no colour from a hover style in gpui, so both
            // looks are here, one over the other, and one of them is seen.
            item.text(TEXT_MD)
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed))
                .child(look(t.text_secondary).group_hover(ITEM, |s| s.invisible()))
                .child(
                    look(primary)
                        .absolute()
                        .inset_0()
                        .px(px(SP_8))
                        .invisible()
                        .group_hover(ITEM, |s| s.visible()),
                )
        };
        item.when(ringed, |item| {
            item.child(focus_ring(Ring::Inside, R_MD, cx))
        })
    }

    fn content(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut groups = Vec::new();
        for rows in self.shown_groups() {
            let rows: Vec<_> = rows
                .into_iter()
                .map(|row| self.row(row, t, window, cx))
                .collect();
            if !groups.is_empty() {
                groups.push(super::parts::divider(t).into_any_element());
            }
            let group = div().flex().flex_col().gap(px(SP_12)).children(rows);
            groups.push(group.into_any_element());
        }
        let scrollbar = self.scrollbar.clone();
        let column = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .max_w(px(SETTINGS_CONTENT_W))
            .child(
                div()
                    .mb(px(SP_16))
                    .text(TEXT_LG)
                    .text_color(t.text_primary)
                    .child(SECTIONS[self.section].name),
            )
            .children(groups);
        // The scrollbar lies over the edge of what scrolls and stays.
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .bg(t.bg_sheet)
            .child(
                div()
                    .id("content")
                    .debug_selector(|| "content".into())
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_scroll_wheel(move |_, _, cx| scrollbar.update(cx, Scrollbar::show))
                    .p(px(SP_24))
                    .child(column),
            )
            .child(self.scrollbar.clone())
            .child(self.reveal.keeper(&self.scroll, &self.scrollbar))
    }

    /// What counts, once every change has its answer.
    #[cfg(test)]
    pub(crate) fn settled(&self) -> Option<&Settings> {
        let mut unanswered = self.wishes.changes();
        unanswered.next().is_none().then_some(&self.values)
    }

    #[cfg(test)]
    pub(crate) fn ffmpeg_shown(&self) -> &Ffmpeg {
        &self.facts.ffmpeg
    }

    #[cfg(test)]
    pub(crate) fn version_number(&self) -> SharedString {
        self.facts.version.clone()
    }

    /// What is wrong in the table of times, and in the dialog of a category.
    #[cfg(test)]
    pub(crate) fn errors_inside(&self, cx: &App) -> Vec<SharedString> {
        let mut errors = self.time_errors(cx);
        if let Some((Over::Category(dialog), _)) = &self.over {
            errors.extend(dialog.read(cx).errors(cx));
        }
        errors
    }

    #[cfg(test)]
    pub(crate) fn section_names(&self) -> Vec<&'static str> {
        self.shown_sections().map(|ix| SECTIONS[ix].name).collect()
    }

    /// Says under a row why what the user wanted of it can't be.
    pub(super) fn set_refusal(&mut self, row: Row, why: SharedString, cx: &mut Context<Self>) {
        self.refused.insert(row, why);
        cx.notify();
    }

    pub(super) fn clear_refusal(&mut self, row: Row, cx: &mut Context<Self>) {
        if self.refused.remove(&row).is_some() {
            cx.notify();
        }
    }

    /// Why the last change of a row was refused.
    pub(super) fn refusal(&self, row: Row) -> Option<SharedString> {
        self.refused.get(&row).cloned()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        self.reveal.follow(window.focused(cx), is_keyboard_nav(cx));
        let nav = self.nav(&t, window, cx).into_any_element();
        let content = self.content(&t, window, cx);
        keyboard_root(div(), &self.root)
            .capture_key_up(cx.listener(|view, event, _, _| view.return_held.key_up(event)))
            .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.return_held.key_down(event);
                if event.keystroke.key == "escape" && view.stop_drag(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .relative()
            .flex()
            .size_full()
            .bg(t.bg_sheet)
            .font_family(self.font)
            .features(features_ui())
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .child(nav)
            .child(content)
            .children(self.over.as_ref().map(|(over, _)| over.view()))
            .children(self.cookies.as_ref().and_then(|table| table.dialog(cx)))
    }
}
