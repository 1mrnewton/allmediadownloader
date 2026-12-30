//! The row about ffmpeg, which some formats need: what is known of it, the
//! choice of another one, and how to install it where there is none.

use std::path::{Path, PathBuf};

use allmedia_core::{self as core, settings::Change};
use gpui::{ClipboardItem, Context, Div, SharedString, div, prelude::*, px};

use super::view::{PathKind, SettingsEvent, SettingsView};
use crate::{
    theme::{FeaturesExt, SP_4, SP_8, TEXT_MD, TEXT_SM, TextExt, Theme, features_data},
    ui::{Button, ButtonKind, ButtonSize, IconButton, mark, path_field, path_line},
};

/// What is known of the ffmpeg here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ffmpeg {
    pub(crate) state: FfmpegState,
    /// Why one that is here is of no use, if it matters: the user chose it,
    /// or there is no other. One sentence or two.
    pub(crate) problem: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FfmpegState {
    /// It is being looked for.
    Looking,
    Found {
        version: SharedString,
        path: PathBuf,
    },
    NotFound,
}

impl Ffmpeg {
    pub(crate) const LOOKING: Self = Self {
        state: FfmpegState::Looking,
        problem: None,
    };

    /// What the core found. `chosen` is the file that the user named.
    pub(crate) fn of(found: &core::Ffmpeg, chosen: Option<&Path>) -> Self {
        let state = match &found.used {
            Some(used) => FfmpegState::Found {
                version: used.version.clone().into(),
                path: used.path.clone(),
            },
            None => FfmpegState::NotFound,
        };
        let passed_over = found.passed_over.iter();
        let passed_over = passed_over.map(|one| (one.program.as_path(), one.reason.as_str()));
        Self {
            problem: problem(found.used.is_some(), passed_over, chosen),
            state,
        }
    }

    pub(crate) fn is_found(&self) -> bool {
        matches!(self.state, FfmpegState::Found { .. })
    }
}

/// Why the file that was chosen is not the one that is used, or why there is
/// none although there is one: the programs that the core passed over, each
/// with its reason.
fn problem<'a>(
    is_found: bool,
    passed_over: impl Iterator<Item = (&'a Path, &'a str)> + Clone,
    chosen: Option<&Path>,
) -> Option<SharedString> {
    // The core says it in words. Every other reason is a file that is not
    // there, or is something else.
    let is_too_old = |reason: &str| reason.ends_with("is too old");
    if let Some((program, reason)) = passed_over
        .clone()
        .find(|(program, _)| Some(*program) == chosen)
    {
        return Some(if is_too_old(reason) {
            format!("{reason}. Install a newer one.").into()
        } else if program.exists() {
            "The chosen file is not ffmpeg.".into()
        } else {
            "The chosen file isn’t there any more.".into()
        });
    }
    let mut old = passed_over.filter(|(_, reason)| is_too_old(reason));
    let (_, reason) = old.next().filter(|_| !is_found)?;
    Some(format!("{reason}. Install a newer one.").into())
}

/// The line that installs it on this system. Nothing is installed by the app.
pub(super) const INSTALL: &str = if cfg!(target_os = "macos") {
    "brew install ffmpeg"
} else if cfg!(windows) {
    "winget install ffmpeg"
} else {
    "sudo apt install ffmpeg"
};

impl SettingsView {
    /// What is known of it, how to get it if it is not there, then the choice
    /// of another one.
    pub(super) fn ffmpeg(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let state = &self.facts.ffmpeg.state;
        let (sign, text, path) = match state {
            FfmpegState::Looking => (None, "Looking for it…".into(), None),
            FfmpegState::Found { version, path } => (
                Some(("mark-done", t.state_done)),
                format!("Found: version {version}"),
                Some(path),
            ),
            FfmpegState::NotFound => (
                Some(("mark-warning", t.state_warning)),
                "Not found".into(),
                None,
            ),
        };
        let again = Button::new("Check again", "Check again")
            .size(ButtonSize::Small)
            .disabled(*state == FfmpegState::Looking)
            .on_press(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::LookForFfmpeg)));
        let status = div()
            .flex()
            .items_center()
            .gap(px(SP_4))
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .children(sign.map(|(glyph, ink)| mark(glyph, ink)))
            .child(text)
            .child(div().flex_none().ml(px(SP_4)).child(again));
        let chosen = self.values.ffmpeg.as_deref();
        // One that was chosen is in the path field.
        let path = path
            .filter(|path| chosen != Some(path.as_path()))
            .map(|path| {
                div()
                    .text(TEXT_SM)
                    .text_color(t.text_secondary)
                    .features(features_data())
                    .child(path_line("ffmpeg path", path))
            });
        let none = if self.facts.ffmpeg.is_found() {
            "Found automatically"
        } else {
            "No file chosen"
        };
        let locate = Button::new("Locate ffmpeg…", "Locate ffmpeg…").on_press(cx.listener(
            |view, _, window, cx| {
                let change = |path| Change::Ffmpeg(Some(path));
                view.choose_path(PathKind::Program, change, window, cx);
            },
        ));
        let buttons = div()
            .flex()
            .items_center()
            .gap(px(SP_4))
            .child(locate)
            .when(chosen.is_some(), |buttons| {
                buttons.child(
                    IconButton::new("find ffmpeg", "close", "Find it automatically").on_press(
                        cx.listener(|view, _, _, cx| view.change(Change::Ffmpeg(None), cx)),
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
            .when(*state == FfmpegState::NotFound, |row| {
                row.child(self.install_line(t, cx))
            })
            .child(path_field(chosen, none, buttons, t).mt(px(SP_4)))
    }

    /// The line to copy into a terminal.
    fn install_line(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let label = if self.is_line_copied {
            "Copied"
        } else {
            "Copy"
        };
        let copy = Button::new("copy install line", label)
            .kind(ButtonKind::Quiet)
            .size(ButtonSize::Small)
            .on_press(cx.listener(|view, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(INSTALL.to_owned()));
                view.is_line_copied = true;
                cx.notify();
            }));
        div()
            .debug_selector(|| "install line".into())
            .flex()
            .items_center()
            .gap(px(SP_8))
            .text(TEXT_SM)
            .text_color(t.text_secondary)
            .child("Install it with")
            .child(
                div()
                    .text_color(t.text_primary)
                    .features(features_data())
                    .child(INSTALL),
            )
            .child(copy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_said_why_a_file_is_of_no_use() {
        let told = |is_found, passed_over: &[(&str, &str)], chosen: Option<&str>| {
            let passed_over = passed_over
                .iter()
                .map(|(file, why)| (Path::new(*file), *why));
            let told = problem(is_found, passed_over, chosen.map(Path::new));
            told.map(|text| text.to_string())
        };
        let said = |text: &str| Some(text.to_owned());
        let old = [("/opt/ffmpeg", "ffmpeg 4.2 is too old")];
        let too_old = said("ffmpeg 4.2 is too old. Install a newer one.");
        assert_eq!(told(true, &[], None), None);
        assert_eq!(told(false, &[], None), None);
        // Nobody asked for it, and there is another.
        assert_eq!(told(true, &old, None), None);
        assert_eq!(told(true, &old, Some("/opt/ffmpeg")), too_old);
        assert_eq!(told(false, &old, None), too_old);
        let here = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert_eq!(
            told(false, &[(here, "it can't be started")], Some(here)),
            said("The chosen file is not ffmpeg.")
        );
        let gone = "/there/is/no/ffmpeg";
        assert_eq!(
            told(true, &[(gone, "it can't be started")], Some(gone)),
            said("The chosen file isn’t there any more.")
        );
    }
}
