//! The rows of the sections: a label, a control and what there is to say
//! about it.

use std::path::PathBuf;

use allmedia_core::settings::{Change, Limit};
use gpui::{AnyElement, Context, Div, IntoElement, SharedString, Window, div, prelude::*, px};

use super::{
    parts::{is_narrow, note},
    values::Row,
    view::{Ffmpeg, PathKind, SettingsEvent, SettingsView, Update},
    words::{Choices, System},
};
use crate::{
    theme::{
        CONTROL_MD, CONTROL_SM, FeaturesExt, SETTINGS_HELP_W, SETTINGS_LABEL_W, SP_2, SP_4, SP_8,
        SP_12, TEXT_MD, TEXT_SM, TextExt, Theme, features_data,
    },
    ui::{
        Button, ButtonKind, ButtonSize, Checkbox, IconButton, Segmented, mark, path_field,
        path_line,
    },
};

/// A row of the form.
struct FormRow {
    label: &'static str,
    /// How high the first line of the control is. The label stands level with
    /// it.
    line: f32,
    control: AnyElement,
    error: Option<SharedString>,
    help: Option<SharedString>,
}

impl FormRow {
    fn new(label: &'static str, control: impl IntoElement) -> Self {
        Self {
            label,
            line: CONTROL_MD,
            control: control.into_any_element(),
            error: None,
            help: None,
        }
    }

    /// The label of a checkbox is its own.
    fn checkbox(control: impl IntoElement) -> Self {
        Self {
            line: CONTROL_SM,
            ..Self::new("", control)
        }
    }

    fn help(mut self, help: impl Into<SharedString>) -> Self {
        self.help = Some(help.into());
        self
    }

    fn error(mut self, error: Option<SharedString>) -> Self {
        self.error = error;
        self
    }

    fn draw(self, narrow: bool, t: &Theme) -> Div {
        // The widest control, a select that says "Keep downloading in the
        // background", needs a little more than the smallest window leaves.
        let label_width = if narrow {
            SETTINGS_LABEL_W - SP_8
        } else {
            SETTINGS_LABEL_W
        };
        let notes = div()
            .max_w(px(SETTINGS_HELP_W))
            .children(self.error.map(|error| note(error, t.state_failed)))
            .children(self.help.map(|help| note(help, t.text_tertiary)));
        div()
            .flex()
            .items_start()
            .child(
                div()
                    .flex_none()
                    .w(px(label_width))
                    .pr(px(SP_8))
                    // Level with the text of the control.
                    .py(px((self.line - TEXT_MD.line) / 2.))
                    .text(TEXT_MD)
                    .text_color(t.text_primary)
                    .child(self.label),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .items_start()
                    .child(self.control)
                    .child(notes),
            )
    }
}

impl SettingsView {
    pub(super) fn row(
        &mut self,
        row: Row,
        t: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let drawn = match row {
            Row::Times => return self.times_table(t, window, cx).into_any_element(),
            Row::Categories => return self.category_table(t, window, cx).into_any_element(),
            Row::Scheduled => {
                // It stands over its table and not beside a label.
                let on = self.values.scheduled;
                let control = Checkbox::new("scheduled", "Download only at set times", on)
                    .on_change(cx.listener(|view, on: &bool, window, cx| {
                        view.settle(window, cx);
                        view.change(Change::Scheduled(*on), cx);
                    }));
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .child(control)
                    .children(self.refusal(row).map(|text| note(text, t.state_failed)))
            }
            row => self.form_row(row, t, cx).draw(is_narrow(window), t),
        };
        let drawn = self.reveal.part((row, 0), drawn, window, cx);
        // The tests know the rows by their names.
        drawn
            .debug_selector(move || format!("row {row:?}"))
            .into_any_element()
    }

    fn form_row(&self, row: Row, t: &Theme, cx: &mut Context<Self>) -> FormRow {
        let values = &self.values;
        let drawn = match row {
            Row::Theme => FormRow::new(
                "Theme",
                self.segmented("theme", values.theme, Change::Theme, cx),
            ),
            Row::Density => FormRow::new(
                "Density",
                self.segmented("density", values.density, Change::Density, cx),
            )
            .help("Compact shows one line for each download."),
            Row::ReduceMotion => FormRow::checkbox(self.checkbox(
                "Reduce motion",
                values.reduce_motion,
                Change::ReduceMotion,
                cx,
            ))
            .help("Stops the moving bar and the spinner, and opens panels without a fade."),
            Row::OnClose => FormRow::new("When the window is closed", self.select(row).clone())
                .help(System::HERE.on_close_help()),
            Row::Notify => FormRow::checkbox(self.checkbox(
                "Tell me when downloads finish or fail",
                values.notify,
                Change::Notify,
                cx,
            )),
            Row::WatchClipboard => FormRow::checkbox(self.checkbox(
                "Watch the clipboard for links",
                values.watch_clipboard,
                Change::WatchClipboard,
                cx,
            ))
            .help(
                "When you copy a link, the app offers to download it. Nothing is added by itself.",
            ),
            Row::SaveTo => FormRow::new(
                "Save to",
                path_field(
                    Some(self.save_to()),
                    "",
                    self.choose(
                        "choose folder",
                        PathKind::Folder,
                        |path| Change::SaveTo(Some(path)),
                        cx,
                    ),
                    t,
                )
                .max_w_full(),
            )
            .help("Categories can send some kinds of file to other folders."),
            Row::DownloadsAtOnce => FormRow::new("Downloads at once", self.field(row).clone())
                .help("The rest wait in the queue."),
            Row::Connections => {
                FormRow::new("Connections for each download", self.field(row).clone())
                    .help("Some servers allow fewer. The app then uses what it gets.")
            }
            Row::WhenDone => FormRow::new("When a download finishes", self.select(row).clone()),
            Row::WhenAllDone => {
                FormRow::new("When everything has finished", self.select(row).clone())
                    .help("Asks first and waits 60 seconds, so it can be cancelled.")
            }
            Row::ThenRun => FormRow::new(
                "Then run",
                div()
                    .w_full()
                    .max_w(px(SETTINGS_HELP_W))
                    .child(self.field(row).clone()),
            )
            .help("Runs after each download, with the file’s path as the last argument."),
            Row::LimitDownload => self
                .limit_row(
                    row,
                    "Limit download speed",
                    values.limit_download,
                    Change::LimitDownload,
                    cx,
                )
                .help(
                    "Applies to all downloads together. The meter in the main window shows and \
                     changes the same limit.",
                ),
            Row::LimitUpload => self
                .limit_row(
                    row,
                    "Limit upload speed",
                    values.limit_upload,
                    Change::LimitUpload,
                    cx,
                )
                .help("For torrents."),
            Row::AskQuality => FormRow::new("Ask for quality", self.select(row).clone())
                .help("With Never, videos start at once at the default quality."),
            Row::DefaultQuality => FormRow::new("Default quality", self.select(row).clone()),
            Row::Subtitles => FormRow::new("Subtitles", self.select(row).clone())
                .help("Downloaded when the video has them in this language."),
            Row::Ffmpeg => FormRow {
                line: TEXT_MD.line,
                ..FormRow::new("ffmpeg", self.ffmpeg(t, cx))
            }
            .help(
                "Needed only for formats the app can’t join by itself. The app never installs it.",
            ),
            Row::Version => FormRow {
                line: TEXT_MD.line,
                ..FormRow::new("Version", self.version(t, cx))
            },
            Row::CheckUpdates => FormRow::checkbox(self.checkbox(
                "Check for updates by itself",
                values.check_updates,
                Change::CheckUpdates,
                cx,
            ))
            .help(
                "Looks at the project’s releases on GitHub. Nothing about this computer is sent.",
            ),
            Row::Data => FormRow::new(
                "Data",
                quiet_buttons([
                    self.tell("Open data folder", SettingsEvent::OpenDataFolder, cx),
                    self.tell("Open crash reports", SettingsEvent::OpenCrashReports, cx),
                ]),
            ),
            Row::Licences => FormRow::new(
                "Licences",
                quiet_buttons([Button::new("licences", "Show licences")
                    .kind(ButtonKind::Quiet)
                    .on_press(cx.listener(|view, _, window, cx| view.show_licences(window, cx)))]),
            ),
            // Drawn by themselves.
            Row::Scheduled | Row::Times | Row::Categories => FormRow::new("", div()),
        };
        let error = match row {
            Row::DownloadsAtOnce
            | Row::Connections
            | Row::ThenRun
            | Row::LimitDownload
            | Row::LimitUpload => self.field(row).read(cx).error().cloned(),
            row => self.refusal(row),
        };
        drawn.error(error)
    }

    fn segmented<T: Choices>(
        &self,
        id: &'static str,
        value: T,
        change: fn(T) -> Change,
        cx: &mut Context<Self>,
    ) -> Segmented {
        Segmented::new(id, T::labels(), value.place()).on_change(cx.listener(
            move |view, ix: &usize, _, cx| {
                if let Some(chosen) = T::ALL.get(*ix) {
                    view.change(change(chosen.clone()), cx);
                }
            },
        ))
    }

    fn checkbox(
        &self,
        label: &'static str,
        on: bool,
        change: fn(bool) -> Change,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        Checkbox::new(label, label, on)
            .on_change(cx.listener(move |view, on: &bool, _, cx| view.change(change(*on), cx)))
    }

    /// A checkbox that switches a number on, with its field in the same line.
    fn limit_row(
        &self,
        row: Row,
        label: &'static str,
        limit: Limit,
        change: fn(Limit) -> Change,
        cx: &mut Context<Self>,
    ) -> FormRow {
        let value = move |view: &Self| match row {
            Row::LimitUpload => view.wanted().limit_upload,
            _ => view.wanted().limit_download,
        };
        let checkbox = Checkbox::new(label, label, limit.on).on_change(cx.listener(
            move |view, on: &bool, window, cx| {
                // What is still being typed is the number to go on with.
                view.read_field(row, window, cx);
                let limit = Limit {
                    on: *on,
                    ..value(view)
                };
                view.change(change(limit), cx);
            },
        ));
        FormRow::new(
            "",
            div()
                .flex()
                .items_center()
                .max_w_full()
                .gap(px(SP_8))
                .child(div().flex_none().child(checkbox))
                .child(self.field(row).clone()),
        )
    }

    fn choose(
        &self,
        id: &'static str,
        kind: PathKind,
        change: fn(PathBuf) -> Change,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id, "Choose…").on_press(cx.listener(move |view, _, window, cx| {
            view.choose_path(kind, change, window, cx);
        }))
    }

    /// A quiet button that only passes the wish on.
    fn tell(&self, label: &'static str, event: SettingsEvent, cx: &mut Context<Self>) -> Button {
        Button::new(label, label)
            .kind(ButtonKind::Quiet)
            .on_press(cx.listener(move |_, _, _, cx| cx.emit(event.clone())))
    }

    /// What is known of ffmpeg, then the choice of another one.
    fn ffmpeg(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let (glyph, ink, text, path) = match &self.facts.ffmpeg {
            Ffmpeg::Found { version, path } => (
                "mark-done",
                t.state_done,
                format!("Found: version {version}"),
                Some(path),
            ),
            Ffmpeg::NotFound => ("mark-warning", t.state_warning, "Not found".into(), None),
            Ffmpeg::OtherFile { path } => (
                "mark-warning",
                t.state_warning,
                "This file is not ffmpeg".into(),
                Some(path),
            ),
        };
        let status = div()
            .flex()
            .items_center()
            .gap(px(SP_4))
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .child(mark(glyph, ink))
            .child(text);
        let chosen = self.values.ffmpeg.as_deref();
        // One that was chosen is in the path field.
        let path = path.filter(|_| chosen.is_none()).map(|path| {
            div()
                .text(TEXT_SM)
                .text_color(t.text_secondary)
                .features(features_data())
                .child(path_line("ffmpeg path", path))
        });
        let is_automatic = chosen.is_none();
        let none = match &self.facts.ffmpeg {
            Ffmpeg::Found { .. } => "Found automatically",
            Ffmpeg::NotFound | Ffmpeg::OtherFile { .. } => "No file chosen",
        };
        let buttons = div()
            .flex()
            .items_center()
            .gap(px(SP_4))
            .child(self.choose(
                "choose ffmpeg",
                PathKind::Program,
                |path| Change::Ffmpeg(Some(path)),
                cx,
            ))
            .when(!is_automatic, |buttons| {
                buttons.child(
                    IconButton::new("find ffmpeg", "close", "Find it automatically").on_press(
                        cx.listener(|view, _, _, cx| {
                            view.change(Change::Ffmpeg(None), cx);
                        }),
                    ),
                )
            });
        div()
            .flex()
            .flex_col()
            // Not only as wide as the texts: the path under the status is cut
            // where the row ends.
            .w_full()
            .child(status)
            .children(path)
            .child(path_field(chosen, none, buttons, t).mt(px(SP_4)))
    }

    /// The version, what is known of a newer one, and the button that looks.
    fn version(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let small = |label: &'static str, event: SettingsEvent, cx: &mut Context<Self>| {
            Button::new(label, label)
                .size(ButtonSize::Small)
                .on_press(cx.listener(move |_, _, _, cx| cx.emit(event.clone())))
        };
        let (state, button) = match &self.facts.update {
            Update::BySystem | Update::NotChecked => (None, None),
            Update::UpToDate { checked } => (Some(format!("Up to date · checked {checked}")), None),
            Update::Checking => (Some("Checking…".into()), None),
            Update::Available { version } => (
                Some(format!("Version {version} is available.")),
                Some(small("Download", SettingsEvent::DownloadUpdate, cx)),
            ),
            Update::Downloading { version, percent } => (
                Some(format!("Downloading version {version} · {percent}%")),
                None,
            ),
            Update::Ready { version } => (
                Some(format!("Version {version} is ready.")),
                Some(small("Restart", SettingsEvent::Restart, cx)),
            ),
            Update::Failed => (
                Some("Couldn’t check for updates. Try again later.".into()),
                None,
            ),
        };
        let at_work = matches!(
            self.facts.update,
            Update::Checking | Update::Downloading { .. }
        );
        let state = state.map(|state| {
            div()
                .flex()
                .items_center()
                .gap(px(SP_8))
                .text(TEXT_SM)
                .text_color(t.text_tertiary)
                .child(state)
                .children(button)
        });
        let check = (self.facts.update != Update::BySystem).then(|| {
            div().flex().mt(px(SP_8)).child(
                Button::new("check for updates", "Check for updates")
                    .disabled(at_work)
                    .on_press(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::CheckForUpdates))),
            )
        });
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .text(TEXT_MD)
                    .text_color(t.text_primary)
                    .features(features_data())
                    .child(self.facts.version.clone()),
            )
            .children(state.map(|state| state.mt(px(SP_2))))
            .children(check)
    }
}

/// Quiet buttons side by side, or one under the other where there is no room.
/// Their words begin where the other controls begin.
fn quiet_buttons<const N: usize>(buttons: [Button; N]) -> Div {
    div()
        .flex()
        .flex_wrap()
        .ml(px(-SP_12))
        .gap(px(SP_4))
        .children(buttons)
}
