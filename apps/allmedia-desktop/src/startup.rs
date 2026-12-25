//! A start that failed: one small window in place of the main one that says
//! why, laid out like a dialog. A second start that could not give its links
//! to the running app says so in the same window.

use std::{
    fmt::{self, Display},
    path::PathBuf,
    process,
};

use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyBinding, KeyDownEvent, Stateful, TitlebarOptions,
    Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use tracing::error;

use crate::{
    APP_ID, APP_NAME, Quit, follow_appearance, log, paths,
    theme::{
        self, BORDER, BUTTON_MIN_W, CONTROL_LG, DIALOG_W, FeaturesExt, KeyboardNav, R_MD, Ring,
        SP_8, SP_12, SP_16, SP_20, TEXT_LG, TEXT_MD, TEXT_MD_STRONG, TEXT_SM, TextExt, Theme,
        ThemeChoice,
    },
    ui,
};

/// The key context of the window: Return and Escape quit in it.
const CONTEXT: &str = "FailedStart";
/// The raw error takes at most this many lines.
const ERROR_LINES: usize = 3;

/// What kept the app from starting.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Cause {
    DataFolder,
    DownloadList,
    /// Another copy of the app runs, and this one gets nothing out of it.
    NoAnswer,
    /// The copy that runs is a build that this one can't talk to.
    OtherVersion,
}

impl Cause {
    fn sentence(self) -> &'static str {
        match self {
            Self::DataFolder => "The data folder can’t be created.",
            Self::DownloadList => {
                "The download list can’t be opened. Another copy of the app may be running, \
                 or the file is damaged."
            }
            Self::NoAnswer => {
                "The app is already running, but it doesn’t answer. Quit it, then start it again."
            }
            Self::OtherVersion => {
                "Another version of the app is running. Quit it, then start this one again."
            }
        }
    }
}

/// What the window says.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Failure {
    title: String,
    sentence: String,
    /// The data folder, where a look into it can help.
    folder: Option<PathBuf>,
    /// The raw error, where there is one.
    error: Option<String>,
}

impl Failure {
    /// The app can't start. `folder` is the data folder.
    pub(crate) fn new(cause: Cause, folder: PathBuf, error: impl Display) -> Self {
        Self {
            title: format!("{APP_NAME} can’t start"),
            sentence: cause.sentence().to_owned(),
            folder: Some(folder),
            error: Some(error.to_string()),
        }
    }

    /// The running app has not taken the links. `why` is a sentence.
    pub(crate) fn not_added(links: usize, why: impl Into<String>, error: Option<String>) -> Self {
        let title = if links == 1 {
            "The link wasn’t added"
        } else {
            "The links weren’t added"
        };
        Self {
            title: title.to_owned(),
            sentence: why.into(),
            folder: None,
            error,
        }
    }

    /// The links were sent, and nobody knows what became of them.
    pub(crate) fn not_answered(links: usize) -> Self {
        let (title, them) = if links == 1 {
            ("The link may not have been added", "it")
        } else {
            ("The links may not have been added", "them")
        };
        Self {
            title: title.to_owned(),
            sentence: format!(
                "The running app didn’t answer. Look in its list before adding {them} again."
            ),
            folder: None,
            error: None,
        }
    }
}

/// On one line, for a terminal.
impl Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}. {}", self.title, self.sentence)?;
        match &self.error {
            Some(error) => write!(f, " ({error})"),
            None => Ok(()),
        }
    }
}

/// Opens the window. From here on every way out of the app, the system's
/// included, ends it with exit code 1.
pub(crate) fn open(failure: Failure, font: &'static str, choice: ThemeChoice, cx: &mut App) {
    // gpui ends the app with code 0 on its own.
    cx.on_app_quit(|_| async { process::exit(1) }).detach();
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.set_global(KeyboardNav::default());
    let context = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("enter", Quit, context),
        KeyBinding::new("escape", Quit, context),
    ]);

    let bounds = Bounds::centered(None, size(px(DIALOG_W), px(usual_height())), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(APP_NAME.into()),
            ..Default::default()
        }),
        is_resizable: false,
        window_background: WindowBackgroundAppearance::Opaque,
        app_id: Some(APP_ID.into()),
        ..Default::default()
    };
    let opened = cx.open_window(options, move |window, cx| {
        follow_appearance(choice, window, cx);
        window.on_window_should_close(cx, |_, cx| {
            cx.quit();
            false
        });
        cx.new(|cx| FailedStart::new(failure, font, window, cx))
    });
    if let Err(e) = opened {
        error!("can't open the window of a failed start: {e:#}");
        cx.quit();
        return;
    }
    cx.activate(true);
}

/// The height with two lines of body, one of path and one of error. The
/// window opens with it, and takes the height of its content when that has
/// been laid out.
fn usual_height() -> f32 {
    let text = TEXT_LG.line + SP_8 + 2. * TEXT_MD.line + SP_12 + 2. * TEXT_SM.line;
    SP_20 + text + SP_20 + CONTROL_LG + SP_20
}

struct FailedStart {
    failure: Failure,
    font: &'static str,
    open_folder: FocusHandle,
    quit: FocusHandle,
}

impl FailedStart {
    fn new(
        failure: Failure,
        font: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let quit = cx.focus_handle().tab_stop(true).tab_index(1);
        window.focus(&quit);
        Self {
            failure,
            font,
            open_folder: cx.focus_handle().tab_stop(true).tab_index(0),
            quit,
        }
    }

    fn render_buttons(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        // The ring shows only to someone who moves with the keyboard.
        let ring = |handle: &FocusHandle, cx: &App| {
            (cx.global::<KeyboardNav>().0 && window.is_window_active() && handle.is_focused(window))
                .then(|| theme::focus_ring(Ring::Outside, R_MD, cx))
        };
        let open_folder = self.failure.folder.clone().map(|folder| {
            secondary_button("open-folder", "Open data folder", t)
                .relative()
                .track_focus(&self.open_folder)
                .on_click(move |_, _, cx| log::show_folder(&folder, cx))
                .children(ring(&self.open_folder, cx))
        });
        let leave = match open_folder {
            // Not "Quit": that would read as quitting the app that runs.
            None => "Close",
            // Windows says "Exit" for leaving an app.
            Some(_) if cfg!(windows) => "Exit",
            Some(_) => "Quit",
        };
        div()
            .flex()
            .justify_end()
            .gap(px(SP_8))
            .children(open_folder)
            .child(
                ui::primary_button("quit", leave, true, t)
                    .min_w(px(BUTTON_MIN_W))
                    .relative()
                    .track_focus(&self.quit)
                    .on_click(|_, _, cx| cx.quit())
                    .children(ring(&self.quit, cx)),
            )
    }
}

impl Render for FailedStart {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let folder = self.failure.folder.as_deref().map(|folder| {
            div()
                .features(theme::features_data())
                .text_color(t.text_secondary)
                .child(paths::shown(folder))
        });
        let error = self.failure.error.clone().map(|error| {
            div()
                .text_color(t.text_tertiary)
                .line_clamp(ERROR_LINES)
                .child(error)
        });
        let details: Vec<Div> = folder.into_iter().chain(error).collect();
        let content = div()
            .flex_none()
            .w_full()
            .p(px(SP_20))
            .flex()
            .flex_col()
            .child(div().text(TEXT_LG).child(self.failure.title.clone()))
            .child(
                div()
                    .mt(px(SP_8))
                    .text_color(t.text_secondary)
                    .child(self.failure.sentence.clone()),
            )
            .when(!details.is_empty(), |content| {
                content.child(div().mt(px(SP_12)).text(TEXT_SM).children(details))
            })
            .child(self.render_buttons(&t, window, cx).mt(px(SP_20)));

        div()
            .key_context(CONTEXT)
            .size_full()
            .flex()
            .flex_col()
            .font_family(self.font)
            .features(theme::features_ui())
            .bg(t.bg_sheet)
            .text(TEXT_MD)
            .text_color(t.text_primary)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "tab" {
                    cx.set_global(KeyboardNav(true));
                    if event.keystroke.modifiers.shift {
                        window.focus_prev();
                    } else {
                        window.focus_next();
                    }
                    cx.notify();
                }
            }))
            .capture_any_mouse_down(cx.listener(|_, _, _, cx| {
                cx.set_global(KeyboardNav(false));
                cx.notify();
            }))
            // The window is as tall as what it says.
            .on_children_prepainted(|children, window, _| {
                let Some(content) = children.first() else {
                    return;
                };
                let now = window.viewport_size();
                if (now.height - content.size.height).abs() >= px(1.) {
                    window.resize(size(now.width, content.size.height.ceil()));
                }
            })
            .child(content)
    }
}

/// A large secondary button, as dialogs have it.
fn secondary_button(id: &'static str, label: &'static str, t: &Theme) -> Stateful<Div> {
    let (hover, pressed, strong) = (t.fill_hover, t.fill_pressed, t.border_strong);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(CONTROL_LG))
        .min_w(px(BUTTON_MIN_W))
        .px(px(SP_16))
        .rounded(px(R_MD))
        .border(px(BORDER))
        .border_color(t.border_control)
        .text(TEXT_MD_STRONG)
        .text_color(t.text_primary)
        .hover(move |s| s.bg(hover).border_color(strong))
        .active(move |s| s.bg(pressed).border_color(strong))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cause_has_a_plain_sentence_of_its_own() {
        let causes = [
            Cause::DataFolder,
            Cause::DownloadList,
            Cause::NoAnswer,
            Cause::OtherVersion,
        ];
        let failures = causes.map(|cause| Failure::new(cause, "/data".into(), "os error 13"));
        for (at, failure) in failures.iter().enumerate() {
            assert_eq!(failure.title, "All Media Downloader can’t start");
            // The raw error stands apart from it, and under the folder.
            assert!(!failure.sentence.contains("os error"));
            assert_eq!(failure.error.as_deref(), Some("os error 13"));
            assert_eq!(failure.folder.as_deref(), Some("/data".as_ref()));
            check(failure);
            assert!(
                failures[..at]
                    .iter()
                    .all(|f| f.sentence != failure.sentence)
            );
        }
    }

    #[test]
    fn links_that_were_not_handed_over_are_counted_right() {
        let titles = |links| {
            let failures = [
                Failure::not_added(links, "The app is closing.", None),
                Failure::not_answered(links),
            ];
            failures.iter().for_each(check);
            // The folder is that of the running app, and it is in order.
            assert!(failures.iter().all(|f| f.folder.is_none()));
            failures.map(|f| f.title)
        };
        assert_eq!(
            titles(1),
            ["The link wasn’t added", "The link may not have been added"]
        );
        assert_eq!(
            titles(2),
            [
                "The links weren’t added",
                "The links may not have been added"
            ]
        );
    }

    /// The rules of the interface's words.
    fn check(failure: &Failure) {
        let (title, sentence) = (&failure.title, &failure.sentence);
        assert!(!title.ends_with('.'), "{title}");
        assert!(sentence.ends_with('.'), "{sentence}");
        let text = format!("{title} {sentence}").to_lowercase();
        for word in ["'", "!", "invalid", "error", "please", "unexpected"] {
            assert!(!text.contains(word), "{word} is in {text}");
        }
    }
}
