//! The words of the settings window (sections 5.13 and 8 of the design
//! system): the names of the choices, and what changes with the system.

use allmedia_core::settings::{
    AskQuality, Density, OnClose, Quality, ThemeChoice, WhenAllDone, WhenDone,
};
use gpui::SharedString;

/// The systems that call some things by other names (§8.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum System {
    Mac,
    Windows,
    Linux,
}

/// What leaves the app, as this system calls it.
pub(crate) fn quit_label() -> &'static str {
    System::HERE.quit()
}

/// Whether this can be chosen here.
#[cfg(test)]
pub(crate) fn when_all_done_offers(wanted: WhenAllDone) -> bool {
    WhenAllDone::ALL.contains(&wanted)
}

/// Where the app stays while its window is closed, as this system calls it.
pub(crate) fn place_of_icon() -> &'static str {
    System::HERE.tray()
}

impl System {
    pub(super) const HERE: Self = if cfg!(target_os = "macos") {
        Self::Mac
    } else if cfg!(windows) {
        Self::Windows
    } else {
        Self::Linux
    };

    /// To leave the app.
    pub(super) fn quit(self) -> &'static str {
        match self {
            Self::Windows => "Exit",
            Self::Mac | Self::Linux => "Quit",
        }
    }

    /// Where the app stays while its window is closed.
    fn tray(self) -> &'static str {
        match self {
            Self::Mac => "the menu bar",
            Self::Windows => "the notification area",
            Self::Linux => "the tray",
        }
    }

    pub(super) fn on_close_help(self) -> SharedString {
        format!(
            "While anything is downloading, seeding or scheduled, the app stays in {}.",
            self.tray()
        )
        .into()
    }
}

/// A value that is chosen from a few.
pub(super) trait Choices: Clone + PartialEq + 'static {
    /// In the order they are offered.
    const ALL: &'static [Self];

    fn label(&self) -> SharedString;

    fn labels() -> Vec<SharedString> {
        Self::ALL.iter().map(|one| one.label()).collect()
    }

    /// The place among [`Self::ALL`]. Past the end when it is not offered.
    fn place(&self) -> usize {
        let place = Self::ALL.iter().position(|one| one == self);
        place.unwrap_or(Self::ALL.len())
    }
}

impl Choices for ThemeChoice {
    const ALL: &'static [Self] = &[Self::System, Self::Light, Self::Dark];

    fn label(&self) -> SharedString {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
        .into()
    }
}

impl Choices for Density {
    const ALL: &'static [Self] = &[Self::Comfortable, Self::Compact];

    fn label(&self) -> SharedString {
        match self {
            Self::Comfortable => "Comfortable",
            Self::Compact => "Compact",
        }
        .into()
    }
}

impl Choices for OnClose {
    const ALL: &'static [Self] = &[Self::KeepRunning, Self::Quit];

    fn label(&self) -> SharedString {
        match self {
            Self::KeepRunning => "Keep downloading in the background",
            Self::Quit => System::HERE.quit(),
        }
        .into()
    }
}

impl Choices for WhenDone {
    const ALL: &'static [Self] = &[Self::Nothing, Self::Show, Self::Open];

    fn label(&self) -> SharedString {
        match self {
            Self::Nothing => "Do nothing",
            Self::Show => "Show it in the folder",
            Self::Open => "Open it",
        }
        .into()
    }
}

impl Choices for WhenAllDone {
    #[cfg(not(windows))]
    const ALL: &'static [Self] = &[Self::Nothing, Self::Sleep, Self::ShutDown];
    /// Nothing that comes with Windows puts it to sleep (`notices/power.rs`).
    #[cfg(windows)]
    const ALL: &'static [Self] = &[Self::Nothing, Self::ShutDown];

    fn label(&self) -> SharedString {
        match self {
            Self::Nothing => "Do nothing",
            Self::Sleep => "Sleep",
            Self::ShutDown => "Shut down",
        }
        .into()
    }
}

impl Choices for AskQuality {
    const ALL: &'static [Self] = &[Self::Always, Self::Playlists, Self::Never];

    fn label(&self) -> SharedString {
        match self {
            Self::Always => "Always",
            Self::Playlists => "Only for playlists",
            Self::Never => "Never, use my default",
        }
        .into()
    }
}

impl Choices for Quality {
    const ALL: &'static [Self] = &[
        Self::Best,
        Self::UpTo(2160),
        Self::UpTo(1440),
        Self::UpTo(1080),
        Self::UpTo(720),
        Self::UpTo(480),
        Self::Compatible,
        Self::Audio,
    ];

    fn label(&self) -> SharedString {
        match self {
            Self::Best => "Best available".into(),
            Self::UpTo(lines) => format!("Up to {lines}p").into(),
            Self::Compatible => "Most compatible".into(),
            Self::Audio => "Audio only".into(),
            // Set from outside of the app, and shown as it is.
            Self::Selector(text) => text.clone().into(),
        }
    }
}

/// The speeds a time of the schedule can be limited to, in KB/s: those of the
/// speed-limit menu (§5.9).
pub(super) const TIME_LIMITS: [Option<u32>; 6] = [
    None,
    Some(512),
    Some(1024),
    Some(2 * 1024),
    Some(5 * 1024),
    Some(10 * 1024),
];

/// "No limit", "512 KB/s", "2 MB/s".
pub(super) fn time_limit(kbs: Option<u32>) -> SharedString {
    match kbs {
        None => "No limit".into(),
        Some(kbs) if kbs >= 1024 && kbs % 1024 == 0 => format!("{} MB/s", kbs / 1024).into(),
        Some(kbs) => format!("{kbs} KB/s").into(),
    }
}

/// The languages that subtitles can be asked for in, by name.
pub(super) const LANGUAGES: [(&str, &str); 49] = [
    ("af", "Afrikaans"),
    ("ak", "Akan"),
    ("am", "Amharic"),
    ("ar", "Arabic"),
    ("bn", "Bengali"),
    ("bg", "Bulgarian"),
    ("zh", "Chinese"),
    ("hr", "Croatian"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("nl", "Dutch"),
    ("en", "English"),
    ("ee", "Ewe"),
    ("fil", "Filipino"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("de", "German"),
    ("el", "Greek"),
    ("ha", "Hausa"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hu", "Hungarian"),
    ("ig", "Igbo"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("ms", "Malay"),
    ("no", "Norwegian"),
    ("fa", "Persian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sr", "Serbian"),
    ("sk", "Slovak"),
    ("es", "Spanish"),
    ("sw", "Swahili"),
    ("sv", "Swedish"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("tw", "Twi"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("vi", "Vietnamese"),
    ("yo", "Yoruba"),
    ("zu", "Zulu"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_follow_the_system() {
        let help = |system: System| system.on_close_help().to_string();
        assert!(help(System::Mac).ends_with("stays in the menu bar."));
        assert!(help(System::Windows).ends_with("stays in the notification area."));
        assert!(help(System::Linux).ends_with("stays in the tray."));
        assert_eq!(System::Windows.quit(), "Exit");
        assert_eq!(System::Mac.quit(), "Quit");
    }

    #[test]
    fn a_speed_is_written_as_in_the_menu() {
        let written = TIME_LIMITS.map(|limit| time_limit(limit).to_string());
        assert_eq!(
            written,
            [
                "No limit", "512 KB/s", "1 MB/s", "2 MB/s", "5 MB/s", "10 MB/s"
            ]
        );
        assert_eq!(time_limit(Some(1500)), "1500 KB/s");
    }

    #[test]
    fn languages_are_in_the_order_of_their_names() {
        assert!(LANGUAGES.is_sorted_by_key(|(_, name)| name));
    }

    #[test]
    fn every_choice_is_found_at_its_place() {
        for (place, choice) in Quality::ALL.iter().enumerate() {
            assert_eq!(choice.place(), place);
        }
        // A saved value that is no longer offered.
        assert_eq!(Quality::UpTo(144).place(), Quality::ALL.len());
    }
}
