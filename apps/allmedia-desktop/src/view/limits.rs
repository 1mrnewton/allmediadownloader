//! The limits of a torrent alone (§5.9): the submenus of its row menu, and the
//! dialog that takes a number of the user's own.

use allmedia_core::{
    CoreError, JobId, SeedLimit, TorrentLimits,
    settings::{Limit, RatioLimit, TimeLimit, Values},
};
use gpui::{
    AppContext, ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, KeyDownEvent, ParentElement, Render, Styled, Subscription, Task, Window, div,
    prelude::*, px,
};
use tracing::warn;

use super::{MainView, each, error_text, model::Downloads};
use crate::{
    format,
    settings::{Numbers, RATIO, SEED_MINUTES, SPEED, note, overlay::Overlay},
    theme::{
        BUTTON_MIN_W, DIALOG_TITLE_MAX_LINES, DIALOG_W, FeaturesExt, NUMBER_FIELD_W, SP_8, SP_16,
        SP_20, TEXT_LG, TEXT_MD, TextExt, Theme, features_name,
    },
    ui::{
        Button, ButtonKind, ButtonSize, Field, FieldEvent, FieldLook, MenuEntry, MenuItem,
        close_open_menu, cut_text, cycle_focus, tab_direction, whole_text,
    },
};

/// The speeds that the menus offer, in KB/s, with their names.
const SPEEDS: [(u32, &str); 5] = [
    (512, "512 KB/s"),
    (1024, "1 MB/s"),
    (2 * 1024, "2 MB/s"),
    (5 * 1024, "5 MB/s"),
    (10 * 1024, "10 MB/s"),
];
/// The ratios, in tenths.
const RATIOS: [u32; 4] = [5, 10, 20, 50];
/// The times, in minutes.
const TIMES: [(u32, &str); 3] = [(60, "1 hour"), (24 * 60, "1 day"), (7 * 24 * 60, "1 week")];

/// The general limit holds, now and when it changes.
const AS_IN_SETTINGS: &str = "As in Settings";

/// One thing that can be limited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Download,
    Upload,
    Ratio,
    Time,
}

impl Kind {
    fn numbers(self) -> Numbers {
        match self {
            Self::Download | Self::Upload => SPEED,
            Self::Ratio => RATIO,
            Self::Time => SEED_MINUTES,
        }
    }

    fn unit(self) -> Option<&'static str> {
        match self {
            Self::Download | Self::Upload => Some("KB/s"),
            Self::Ratio => None,
            Self::Time => Some("min"),
        }
    }

    /// The title of the dialog, about this torrent or so many.
    fn title(self, about: &str, are_several: bool) -> String {
        let alone = if are_several {
            "by themselves"
        } else {
            "by itself"
        };
        match self {
            Self::Download => format!("Limit the download of {about}"),
            Self::Upload => format!("Limit the upload of {about}"),
            Self::Ratio | Self::Time => format!("Stop seeding {about} {alone}"),
        }
    }

    fn explained(self, are_several: bool) -> &'static str {
        match (self, are_several) {
            (Self::Download | Self::Upload, _) => {
                "The limit in Settings counts as well: the lower of the two holds."
            }
            (Self::Ratio, false) => {
                "It stops when it has uploaded this many times what it has downloaded. This takes \
                 the place of what Settings says."
            }
            (Self::Ratio, true) => {
                "Each stops when it has uploaded this many times what it has downloaded. This \
                 takes the place of what Settings says."
            }
            (Self::Time, false) => {
                "It stops when it has been seeding for this long. This takes the place of what \
                 Settings says."
            }
            (Self::Time, true) => {
                "Each stops when it has been seeding for this long. This takes the place of what \
                 Settings says."
            }
        }
    }

    /// `limits` with this number for it. The other number of the two that end
    /// the seeding is switched off.
    fn set(self, limits: &mut TorrentLimits, number: u32) {
        let speed = Some(u64::from(number) * 1024);
        let ends = |tenths: Option<u32>, minutes: Option<u32>| SeedLimit {
            ratio: RatioLimit {
                on: tenths.is_some(),
                tenths: tenths.unwrap_or(10),
            },
            time: TimeLimit {
                on: minutes.is_some(),
                minutes: minutes.unwrap_or(60),
            },
        };
        match self {
            Self::Download => limits.download = speed,
            Self::Upload => limits.upload = speed,
            Self::Ratio => limits.seeding = Some(ends(Some(number), None)),
            Self::Time => limits.seeding = Some(ends(None, Some(number))),
        }
    }

    /// The number that `limits` have for it.
    fn of(self, limits: &TorrentLimits) -> Option<u32> {
        let speed = |speed: Option<u64>| speed.and_then(|it| u32::try_from(it / 1024).ok());
        match self {
            Self::Download => speed(limits.download),
            Self::Upload => speed(limits.upload),
            Self::Ratio => limits.seeding.and_then(|it| of_ratio(it.ratio)),
            Self::Time => limits.seeding.and_then(|it| of_time(it.time)),
        }
    }

    /// The number as a menu says it.
    fn said(self, number: u32) -> String {
        match self {
            Self::Download | Self::Upload => {
                let named = SPEEDS.iter().find(|(speed, _)| *speed == number);
                match named {
                    Some((_, name)) => (*name).to_owned(),
                    None => format!("{} KB/s", format::count(number as usize)),
                }
            }
            Self::Ratio => format!("Ratio {}", RATIO.shown(number)),
            Self::Time => {
                let named = TIMES.iter().find(|(minutes, _)| *minutes == number);
                match named {
                    Some((_, name)) => (*name).to_owned(),
                    None => format!("{} min", format::count(number as usize)),
                }
            }
        }
    }
}

fn of_ratio(limit: RatioLimit) -> Option<u32> {
    limit.on.then_some(limit.tenths)
}

fn of_time(limit: TimeLimit) -> Option<u32> {
    limit.on.then_some(limit.minutes)
}

/// What the user chose in a menu, for some torrents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wish {
    To(Kind, u32),
    /// Nothing ends the seeding but the user.
    Endless,
    /// The limit in Settings holds again for this one thing.
    AsInSettings(Kind),
}

impl Wish {
    fn apply(self, limits: &mut TorrentLimits) {
        match self {
            Self::To(kind, number) => kind.set(limits, number),
            Self::Endless => {
                // Both are off, with any number.
                Kind::Ratio.set(limits, 10);
                if let Some(seeding) = &mut limits.seeding {
                    seeding.ratio.on = false;
                }
            }
            Self::AsInSettings(Kind::Download) => limits.download = None,
            Self::AsInSettings(Kind::Upload) => limits.upload = None,
            Self::AsInSettings(Kind::Ratio | Kind::Time) => limits.seeding = None,
        }
    }

    /// Whether `limits` are like this already.
    fn holds(self, limits: &TorrentLimits) -> bool {
        match self {
            Self::To(kind, number) => kind.of(limits) == Some(number),
            Self::Endless => limits.seeding.is_some_and(|it| !it.ratio.on && !it.time.on),
            Self::AsInSettings(Kind::Download) => limits.download.is_none(),
            Self::AsInSettings(Kind::Upload) => limits.upload.is_none(),
            Self::AsInSettings(Kind::Ratio | Kind::Time) => limits.seeding.is_none(),
        }
    }
}

impl Downloads {
    /// The limits of those of these that are torrents.
    fn own_limits(&self, ids: &[JobId]) -> Vec<(JobId, TorrentLimits)> {
        let rows = ids.iter().filter_map(|&id| self.get(id));
        rows.filter_map(|row| Some((row.job.id, row.torrent()?.limits)))
            .collect()
    }
}

/// What the general limit is, for the hint beside `As in Settings`.
fn general_speed(limit: Limit) -> String {
    match limit.on {
        true => Kind::Download.said(limit.kbs),
        false => "No limit".to_owned(),
    }
}

fn general_seeding(values: &Values) -> String {
    let ratio = of_ratio(values.seed_ratio).map(|number| Kind::Ratio.said(number));
    let time = of_time(values.seed_time).map(|number| Kind::Time.said(number));
    match (ratio, time) {
        (Some(ratio), Some(time)) => format!("{ratio} or {time}"),
        (Some(one), None) | (None, Some(one)) => one,
        (None, None) => "Until stopped".to_owned(),
    }
}

impl MainView {
    /// The submenus about the limits of these torrents. None for anything
    /// else. With several selected a tick is on what all of them have.
    pub(super) fn limit_entries(&self, ids: &[JobId], cx: &mut Context<Self>) -> Vec<MenuEntry> {
        let limits = self.list.own_limits(ids);
        if limits.len() != ids.len() || ids.is_empty() {
            return Vec::new();
        }
        let holds = |wish: Wish| limits.iter().all(|(_, limits)| wish.holds(limits));
        let item = |label: String, wish: Wish, cx: &mut Context<Self>| {
            let (main, of) = (cx.weak_entity(), ids.to_vec());
            MenuItem::new(label)
                .checked(holds(wish))
                .on_choose(move |_, cx| {
                    let _ = main.update(cx, |main, cx| main.limit(&of, wish, cx));
                })
        };
        let custom = |label: &'static str, kind: Kind, presets: &[u32], cx: &mut Context<Self>| {
            // A number that no other item has, if they agree on one.
            let own = limits.first().and_then(|(_, limits)| kind.of(limits));
            let own = own.filter(|&own| holds(Wish::To(kind, own)) && !presets.contains(&own));
            let (main, of) = (cx.weak_entity(), ids.to_vec());
            let item = MenuItem::new(label).on_choose(move |window, cx| {
                let _ = main.update(cx, |main, cx| main.ask_for_limit(&of, kind, window, cx));
            });
            match own {
                Some(own) => item.checked(true).shortcut(kind.said(own)),
                None => item,
            }
        };
        let mut speeds = |kind: Kind, general: Limit| -> Vec<MenuEntry> {
            let as_usual = item(AS_IN_SETTINGS.to_owned(), Wish::AsInSettings(kind), cx);
            let mut entries = vec![as_usual.shortcut(general_speed(general)).into()];
            entries.extend(SPEEDS.map(|(speed, name)| {
                let wish = Wish::To(kind, speed);
                MenuEntry::from(item(name.to_owned(), wish, cx))
            }));
            entries.push(MenuEntry::Separator);
            let presets = SPEEDS.map(|(speed, _)| speed);
            entries.push(custom("Custom…", kind, &presets, cx).into());
            entries
        };
        let download = speeds(Kind::Download, self.settings.limit_download);
        let upload = speeds(Kind::Upload, self.settings.limit_upload);

        let as_usual = Wish::AsInSettings(Kind::Ratio);
        let as_usual = item(AS_IN_SETTINGS.to_owned(), as_usual, cx);
        let mut seeding = vec![as_usual.shortcut(general_seeding(&self.settings)).into()];
        seeding.extend(RATIOS.map(|ratio| {
            let wish = Wish::To(Kind::Ratio, ratio);
            MenuEntry::from(item(Kind::Ratio.said(ratio), wish, cx))
        }));
        seeding.push(custom("Custom ratio…", Kind::Ratio, &RATIOS, cx).into());
        seeding.push(MenuEntry::Separator);
        seeding.extend(TIMES.map(|(minutes, name)| {
            let wish = Wish::To(Kind::Time, minutes);
            MenuEntry::from(item(name.to_owned(), wish, cx))
        }));
        let presets = TIMES.map(|(minutes, _)| minutes);
        seeding.push(custom("Custom time…", Kind::Time, &presets, cx).into());
        seeding.push(MenuEntry::Separator);
        seeding.push(item("Until stopped".to_owned(), Wish::Endless, cx).into());

        let arrives = |id: &JobId| self.list.get(*id).is_some_and(|row| !row.is_done());
        let mut entries = Vec::new();
        if ids.iter().any(arrives) {
            entries.push(MenuItem::new("Limit download").submenu(download).into());
        }
        entries.push(MenuItem::new("Limit upload").submenu(upload).into());
        entries.push(MenuItem::new("Seed until").submenu(seeding).into());
        entries
    }

    /// Sets a limit of these torrents. Their others stay as they are.
    fn limit(&mut self, ids: &[JobId], wish: Wish, cx: &mut Context<Self>) {
        let set = self.set_limits(ids, wish);
        self.run(cx, async move |_| set.await);
    }

    fn set_limits(
        &self,
        ids: &[JobId],
        wish: Wish,
    ) -> impl Future<Output = Result<(), CoreError>> + use<> {
        let mut limits = self.list.own_limits(ids);
        for (_, limits) in &mut limits {
            wish.apply(limits);
        }
        let core = self.core.clone();
        async move {
            let ids = limits.iter().map(|(id, _)| *id).collect();
            let of = |id| limits.iter().find(|(other, _)| *other == id);
            each(ids, "limited", async |id| match of(id) {
                Some((_, limits)) => core.set_torrent_limits(id, *limits).await,
                None => Ok(()),
            })
            .await
        }
    }

    /// Asks for a number of the user's own.
    pub(super) fn ask_for_limit(
        &mut self,
        ids: &[JobId],
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let limits = self.list.own_limits(ids);
        let Some((first, own)) = limits.first() else {
            return;
        };
        let are_several = limits.len() > 1;
        let about = match (&limits[..], self.list.get(*first)) {
            ([_], Some(row)) => format!("“{}”", row.name()),
            _ => format!("{} torrents", format::count(limits.len())),
        };
        let general = match kind {
            Kind::Download => self.settings.limit_download.kbs,
            Kind::Upload => self.settings.limit_upload.kbs,
            Kind::Ratio => self.settings.seed_ratio.tenths,
            Kind::Time => self.settings.seed_time.minutes,
        };
        let number = kind.of(own).unwrap_or(general);
        let (main, ids) = (cx.weak_entity(), ids.to_vec());
        let set: Set = Box::new(move |number, cx| {
            let set = main.read_with(cx, |main, _| main.set_limits(&ids, Wish::To(kind, number)));
            cx.spawn(async move |_, _| {
                match set {
                    Ok(set) => set.await,
                    // The window is on its way out.
                    Err(_) => Ok(()),
                }
            })
        });
        let dialog =
            cx.new(|cx| LimitDialog::open(kind, &about, are_several, number, set, window, cx));
        let closed = cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
            this.limiting = None;
            cx.notify();
        });
        self.limiting = Some(Limiting {
            dialog,
            _closed: closed,
        });
        cx.notify();
    }

    pub(super) fn limit_dialog(&self) -> Option<Entity<LimitDialog>> {
        self.limiting.as_ref().map(|open| open.dialog.clone())
    }
}

/// The dialog that takes a number, while it is open.
pub(super) struct Limiting {
    dialog: Entity<LimitDialog>,
    _closed: Subscription,
}

/// Sets the number, or says why not.
type Set = Box<dyn Fn(u32, &mut Context<LimitDialog>) -> Task<Result<(), CoreError>>>;

pub(super) struct LimitDialog {
    kind: Kind,
    title: String,
    explained: &'static str,
    number: Entity<Field>,
    set: Set,
    setting: Option<Task<()>>,
    cancel: FocusHandle,
    action: FocusHandle,
    overlay: Overlay,
    _heard: Subscription,
}

impl EventEmitter<DismissEvent> for LimitDialog {}

impl LimitDialog {
    /// An open menu closes, and the field has the focus.
    fn open(
        kind: Kind,
        about: &str,
        are_several: bool,
        number: u32,
        set: Set,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        close_open_menu(window, cx);
        let look = FieldLook {
            width: Some(NUMBER_FIELD_W),
            unit: kind.unit(),
            steps: true,
            ..FieldLook::default()
        };
        let text = kind.numbers().shown(number);
        let number = cx.new(|cx| Field::new("own limit", look, "", &text, window, cx));
        let heard = cx.subscribe_in(
            &number,
            window,
            |dialog, _, event, window, cx| match event {
                FieldEvent::Entered => dialog.take(window, cx),
                FieldEvent::Step { up, big } => dialog.step(*up, *big, window, cx),
                FieldEvent::Left => {}
            },
        );
        Self {
            kind,
            title: kind.title(about, are_several),
            explained: kind.explained(are_several),
            overlay: Overlay::open(&number.focus_handle(cx), window, cx),
            number,
            set,
            setting: None,
            cancel: cx.focus_handle(),
            action: cx.focus_handle(),
            _heard: heard,
        }
    }

    #[cfg(test)]
    pub(super) fn says(&self) -> (&str, &'static str) {
        (&self.title, self.explained)
    }

    #[cfg(test)]
    pub(super) fn error(&self, cx: &gpui::App) -> Option<String> {
        self.number.read(cx).error().map(ToString::to_string)
    }

    fn step(&mut self, up: bool, big: bool, window: &mut Window, cx: &mut Context<Self>) {
        let numbers = self.kind.numbers();
        self.number.update(cx, |field, cx| {
            let from = numbers
                .read(field.text(cx))
                .or_else(|_| numbers.read(field.settled()));
            let to = numbers.step(from.unwrap_or(numbers.least), up, big);
            field.set_text(&numbers.shown(to), window, cx);
        });
    }

    /// Sets what stands in the field. The dialog closes when it is done.
    fn take(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.setting.is_some() || self.overlay.is_closing() {
            return;
        }
        let number = match self.kind.numbers().read(self.number.read(cx).text(cx)) {
            Ok(number) => number,
            Err(why) => {
                window.focus(&self.number.focus_handle(cx));
                return self.refuse(why, cx);
            }
        };
        let answer = (self.set)(number, cx);
        self.setting = Some(cx.spawn_in(window, async move |dialog, cx| {
            let answer = answer.await;
            let _ = dialog.update_in(cx, |dialog, window, cx| {
                dialog.setting = None;
                match answer {
                    Ok(()) => dialog.overlay.close(window, cx),
                    Err(e) => {
                        warn!("{e}");
                        dialog.refuse(error_text(&e), cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn refuse(&self, why: String, cx: &mut Context<Self>) {
        self.number.update(cx, |field, cx| field.set_error(why, cx));
        cx.notify();
    }

    /// The second half of a double click is no answer when the first one
    /// opened the dialog under the pointer.
    fn on_action(&mut self, click: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if click.click_count() < 2 {
            self.take(window, cx);
        }
    }

    /// Return and Escape belong to the dialog, wherever the focus is in it.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                // Held down since it chose the item in the menu, it is no
                // answer.
                if !event.is_held {
                    if self.cancel.is_focused(window) {
                        self.overlay.close(window, cx);
                    } else {
                        self.take(window, cx);
                    }
                }
            }
            "escape" => {
                cx.stop_propagation();
                self.overlay.close(window, cx);
            }
            _ => {}
        }
    }

    /// Tab goes round inside.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = tab_direction(&event.keystroke) {
            cx.stop_propagation();
            cycle_focus(self.overlay.panel(), back, window, cx);
        }
    }
}

impl Render for LimitDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        // For the tests, which look for them by name.
        let named = |name: &'static str, button: Button| {
            div().debug_selector(move || name.into()).child(button)
        };
        let error = self.number.read(cx).error().cloned();
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(SP_8))
            .mt(px(SP_20))
            .child(named(
                "limit cancel",
                Button::new("cancel", "Cancel")
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .focus_handle(&self.cancel)
                    .on_press(cx.listener(|dialog, _, window, cx| {
                        dialog.overlay.close(window, cx);
                    })),
            ))
            .child(named(
                "limit action",
                Button::new("set", "Set limit")
                    .kind(ButtonKind::Primary)
                    .size(ButtonSize::Large)
                    .min_width(BUTTON_MIN_W)
                    .busy(self.setting.is_some())
                    .focus_handle(&self.action)
                    .on_press(cx.listener(Self::on_action)),
            ));
        let panel = self
            .overlay
            .surface(DIALOG_W, &t)
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .child(
                cut_text("title", self.title.clone(), DIALOG_TITLE_MAX_LINES)
                    .text(TEXT_LG)
                    .features(features_name())
                    .text_color(t.text_primary),
            )
            .child(
                div()
                    .mt(px(SP_8))
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .child(whole_text(self.explained)),
            )
            .child(div().flex().mt(px(SP_16)).child(self.number.clone()))
            .children(error.map(|error| note(whole_text(error), t.state_failed)))
            .child(buttons);
        self.overlay.draw(panel, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wish_changes_one_limit_and_leaves_the_others() {
        let mut limits = TorrentLimits::default();
        let wishes = [
            Wish::To(Kind::Download, 300),
            Wish::To(Kind::Upload, 512),
            Wish::To(Kind::Ratio, 5),
        ];
        for wish in wishes {
            wish.apply(&mut limits);
        }
        assert!(wishes.iter().all(|wish| wish.holds(&limits)));
        assert_eq!(limits.download, Some(300 * 1024));
        // A time takes the place of a ratio, and nothing that of both.
        Wish::To(Kind::Time, 90).apply(&mut limits);
        assert!(!Wish::To(Kind::Ratio, 5).holds(&limits));
        assert_eq!(Kind::Time.of(&limits), Some(90));
        Wish::Endless.apply(&mut limits);
        assert!(Wish::Endless.holds(&limits));
        assert!(!Wish::AsInSettings(Kind::Ratio).holds(&limits));
        for kind in [Kind::Download, Kind::Upload, Kind::Ratio] {
            Wish::AsInSettings(kind).apply(&mut limits);
        }
        assert_eq!(limits, TorrentLimits::default());
    }

    #[test]
    fn what_the_settings_say_stands_beside_as_in_settings() {
        let mut values = Values::default();
        assert_eq!(general_speed(values.limit_download), "No limit");
        values.limit_download.on = true;
        assert_eq!(general_speed(values.limit_download), "1 MB/s");
        values.limit_download.kbs = 12_345;
        assert_eq!(general_speed(values.limit_download), "12,345 KB/s");
        assert_eq!(general_seeding(&values), "Ratio 1.0");
        values.seed_time = TimeLimit {
            on: true,
            minutes: 90,
        };
        assert_eq!(general_seeding(&values), "Ratio 1.0 or 90 min");
        values.seed_ratio.on = false;
        assert_eq!(general_seeding(&values), "90 min");
        values.seed_time.on = false;
        assert_eq!(general_seeding(&values), "Until stopped");
    }
}
