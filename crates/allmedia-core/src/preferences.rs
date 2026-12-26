//! The settings as the core holds them: read from the database once, changed
//! one at a time, and with what the app gave for this run laid over them.
//!
//! They are one JSON value in the store. Versions before this one kept two of
//! them on their own; these are taken over at the first start.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use allmedia_extract::{Preset, Selector};
use allmedia_settings::{
    AskQuality, Change, DOWNLOADS_AT_ONCE, Limit, Problem, Quality, SPEED, Settings,
};
use allmedia_store::{Store, StoreError};
use tracing::{info, warn};

use crate::{CoreConfig, CoreError, DEFAULT_FORMAT, media::parse_selector};

/// Where the settings are.
const SETTINGS: &str = "settings";
/// Where the two that there were before are: a number of bytes per second, 0
/// for no limit, and a number of downloads.
const OLD_SPEED_LIMIT: &str = "speed_limit";
const OLD_MAX_ACTIVE: &str = "max_active";

const KB: u64 = 1024;

/// What a quality is in the language of the format selector
/// ([`crate::Selector`]).
///
/// An app that offers qualities asks the core with this text
/// ([`crate::Choice::Selector`]), so that all of it means the same by them.
/// [`Quality::Audio`] takes a whole video where no sound is served on its
/// own; who wants nothing but sound asks for `ba`.
pub fn selector_for(quality: &Quality) -> String {
    match quality {
        Quality::Best => DEFAULT_FORMAT.to_owned(),
        Quality::UpTo(lines) => Preset::MaxHeight(*lines).selector(),
        Quality::Compatible => Preset::Compatible.selector(),
        Quality::Audio => Preset::Audio.selector(),
        Quality::Selector(text) => text.clone(),
    }
}

/// The change that sets how many downloads run at the same time.
pub(crate) fn at_once(n: usize) -> Change {
    let n = u32::try_from(n).unwrap_or(u32::MAX);
    Change::DownloadsAtOnce(n.clamp(*DOWNLOADS_AT_ONCE.start(), *DOWNLOADS_AT_ONCE.end()))
}

/// The limit that is nearest to this many bytes per second. 0 is none, and
/// then the number in `now` stays for when it is turned on again.
fn limit(now: Limit, bytes_per_sec: u64) -> Limit {
    if bytes_per_sec == 0 {
        return Limit { on: false, ..now };
    }
    let kbs = u32::try_from(bytes_per_sec.saturating_add(KB / 2) / KB).unwrap_or(u32::MAX);
    Limit {
        on: true,
        kbs: kbs.clamp(*SPEED.start(), *SPEED.end()),
    }
}

/// The settings, and what counts instead of them. Only the actor has this.
pub(crate) struct Preferences {
    saved: Arc<Settings>,
    /// Some of what is in the database could not be read, so it is not what
    /// `saved` is. A change writes it anew, also one that changes nothing.
    is_damaged: bool,
    given: Given,
}

/// What the app gave for this run ([`CoreConfig`]).
struct Given {
    /// The system's folder, which counts last.
    downloads: PathBuf,
    save_to: Option<PathBuf>,
    max_active: Option<usize>,
    connections: Option<usize>,
    speed_limit: Option<u64>,
    format: Option<String>,
    ffmpeg: Option<PathBuf>,
}

impl Preferences {
    /// Reads the settings. There always are some: what can't be read has its
    /// default and is said in the log.
    pub(crate) async fn load(store: &Store, config: &CoreConfig) -> Result<Self, CoreError> {
        if let Some(format) = &config.format {
            parse_selector(format)?;
        }
        let given = Given {
            downloads: config.download_dir.clone(),
            save_to: config.save_to.clone(),
            max_active: config.max_active,
            connections: config.connections,
            speed_limit: config.speed_limit,
            format: config.format.clone(),
            ffmpeg: config.ffmpeg.clone(),
        };
        let (saved, is_damaged) = match store.setting(SETTINGS).await {
            Ok(Some(json)) => read(&json),
            Err(StoreError::Corrupt(why)) => {
                warn!("the saved settings can't be read, so all have their defaults: {why}");
                (Settings::default(), true)
            }
            Err(e) => return Err(e.into()),
            // The two old ones are of no use to a run that was given both,
            // such as one of the command line.
            Ok(None) if given.max_active.is_some() && given.speed_limit.is_some() => {
                (Settings::default(), false)
            }
            Ok(None) => take_over(store).await?,
        };
        Ok(Self {
            saved: Arc::new(saved),
            is_damaged,
            given,
        })
    }

    pub(crate) fn saved(&self) -> &Arc<Settings> {
        &self.saved
    }

    /// Makes a change once it is saved. `false`: the setting was that already.
    pub(crate) async fn change(
        &mut self,
        store: &Store,
        change: Change,
    ) -> Result<bool, CoreError> {
        if let Change::DefaultQuality(Quality::Selector(text)) = &change {
            parse_selector(text)?;
        }
        let mut changed = Settings::clone(&self.saved);
        changed.apply(change)?;
        let is_new = changed != *self.saved;
        if is_new || self.is_damaged {
            store.set_setting(SETTINGS, &changed.to_json()).await?;
            self.saved = Arc::new(changed);
            self.is_damaged = false;
        }
        Ok(is_new)
    }

    /// The change that [`crate::CoreHandle::set_speed_limit`] is.
    pub(crate) fn limit_of(&self, bytes_per_sec: u64) -> Change {
        Change::LimitDownload(limit(self.saved.limit_download, bytes_per_sec))
    }

    // ---- what counts now ---------------------------------------------------

    /// In bytes per second, 0 for no limit.
    pub(crate) fn speed_limit(&self) -> u64 {
        let saved = || self.saved.limit_download.bytes_per_second().unwrap_or(0);
        self.given.speed_limit.unwrap_or_else(saved)
    }

    pub(crate) fn max_active(&self) -> usize {
        let saved = || usize::try_from(self.saved.downloads_at_once).unwrap_or(usize::MAX);
        self.given.max_active.unwrap_or_else(saved).max(1)
    }

    pub(crate) fn connections(&self) -> u16 {
        let saved = || u16::try_from(self.saved.connections).ok();
        let given = self.given.connections;
        let given = given.map(|n| u16::try_from(n).unwrap_or(u16::MAX));
        given.or_else(saved).unwrap_or(1)
    }

    /// The folder for new downloads.
    pub(crate) fn folder(&self) -> &Path {
        let saved = || self.saved.download_folder(&self.given.downloads);
        self.given.save_to.as_deref().unwrap_or_else(saved)
    }

    pub(crate) fn ffmpeg(&self) -> Option<&Path> {
        (self.given.ffmpeg.as_deref()).or(self.saved.ffmpeg.as_deref())
    }

    /// The selector for downloads without one of their own.
    pub(crate) fn selector(&self) -> Result<Selector, CoreError> {
        match &self.given.format {
            Some(format) => parse_selector(format),
            None => parse_selector(&selector_for(&self.saved.default_quality)),
        }
    }

    /// For which links the user is asked.
    pub(crate) fn ask_quality(&self) -> AskQuality {
        self.saved.ask_quality
    }
}

/// Reads what was saved, and whether some of it could not be. The log has the
/// name of a setting that can't be read and not what it was: that can be a
/// path or a command.
fn read(json: &str) -> (Settings, bool) {
    let (mut settings, problems) = Settings::from_json(json);
    for problem in &problems {
        match problem {
            Problem::Invalid(wrong) => warn!(
                setting = wrong.field.name(),
                "a saved setting can't be used, so it has its default: {}", wrong.why
            ),
            Problem::Unreadable(why) => {
                warn!("the saved settings can't be read, so all have their defaults: {why}");
            }
            Problem::Version(_) => warn!("the saved settings don't say of which version they are"),
        }
    }
    let mut is_damaged = !problems.is_empty();
    // Only the core knows whether it is a selector.
    if let Quality::Selector(text) = &settings.default_quality
        && let Err(e) = parse_selector(text)
    {
        warn!(
            setting = "default_quality",
            "a saved setting can't be used, so it has its default: {e}"
        );
        is_damaged = settings
            .apply(Change::DefaultQuality(Quality::default()))
            .is_ok();
    }
    (settings, is_damaged)
}

/// The settings of a database from before there was one place for them, and
/// whether one of them could not be read. What there is of them is moved
/// there, so this is done once.
async fn take_over(store: &Store) -> Result<(Settings, bool), StoreError> {
    let speed_limit = old_number(store, OLD_SPEED_LIMIT).await?;
    let max_active = old_number(store, OLD_MAX_ACTIVE).await?;
    let is_damaged = speed_limit.is_err() || max_active.is_err();
    let (speed_limit, max_active) = (speed_limit.ok().flatten(), max_active.ok().flatten());

    let mut settings = Settings::default();
    let changes = [
        speed_limit.map(|bytes| Change::LimitDownload(limit(settings.limit_download, bytes))),
        max_active.map(|n| at_once(usize::try_from(n).unwrap_or(usize::MAX))),
    ];
    for change in changes.into_iter().flatten() {
        if let Err(e) = settings.apply(change) {
            warn!("couldn't take over a setting: {e}");
        }
    }
    if settings != Settings::default() {
        match store.set_setting(SETTINGS, &settings.to_json()).await {
            Ok(()) => info!("took over the settings of an earlier version"),
            // They are where they were, for the next start.
            Err(e) => warn!("couldn't save the settings of an earlier version: {e}"),
        }
    }
    Ok((settings, is_damaged))
}

/// One of the two old settings, `None` if it was never set. The inner error
/// is for one that is there and is no number: the log has a line about it.
async fn old_number(store: &Store, key: &str) -> Result<Result<Option<u64>, ()>, StoreError> {
    let why = match store.setting(key).await {
        Ok(None) => return Ok(Ok(None)),
        Ok(Some(text)) => match text.trim().parse() {
            Ok(number) => return Ok(Ok(Some(number))),
            Err(e) => e.to_string(),
        },
        Err(StoreError::Corrupt(why)) => why,
        Err(e) => return Err(e),
    };
    warn!(
        setting = key,
        "a setting of an earlier version can't be read, so it has its default: {why}"
    );
    Ok(Err(()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    async fn with(store: &Store, config: &CoreConfig) -> Preferences {
        Preferences::load(store, config).await.unwrap()
    }

    #[test]
    fn a_limit_in_bytes_becomes_the_nearest_in_kb() {
        let off = Limit {
            on: false,
            kbs: 300,
        };
        for (bytes, on, kbs) in [
            (0, false, 300),
            (1, true, 1),
            (2 * KB, true, 2),
            (1535, true, 1),
            (1536, true, 2),
            (500 * KB, true, 500),
            (u64::MAX, true, *SPEED.end()),
        ] {
            assert_eq!(limit(off, bytes), Limit { on, kbs }, "{bytes}");
        }
    }

    #[test]
    fn every_quality_has_a_selector_that_parses() {
        for quality in [
            Quality::Best,
            Quality::UpTo(1),
            Quality::UpTo(10_000),
            Quality::Compatible,
            Quality::Audio,
            Quality::Selector("bv*[res<=480]+ba/b".into()),
        ] {
            let text = selector_for(&quality);
            assert!(parse_selector(&text).is_ok(), "{quality:?}: {text}");
        }
    }

    #[tokio::test]
    async fn what_the_app_gives_counts_and_is_not_saved() {
        let store = Store::in_memory().unwrap();
        let bare = CoreConfig::new("/system");
        let mut own = with(&store, &bare).await;
        for change in [
            Change::SaveTo(Some("/mine".into())),
            Change::DownloadsAtOnce(5),
            Change::Connections(6),
            Change::LimitDownload(Limit { on: true, kbs: 7 }),
            Change::DefaultQuality(Quality::Audio),
            Change::Ffmpeg(Some("/mine/ffmpeg".into())),
        ] {
            assert!(own.change(&store, change).await.unwrap());
        }
        let counts = |of: &Preferences| {
            (
                of.folder().to_owned(),
                of.max_active(),
                of.connections(),
                of.speed_limit(),
                of.selector().unwrap(),
                of.ffmpeg().map(Path::to_owned),
            )
        };
        let selector = |text| parse_selector(text).unwrap();
        let mine = (
            PathBuf::from("/mine"),
            5,
            6,
            7 * KB,
            selector("ba/b"),
            Some(PathBuf::from("/mine/ffmpeg")),
        );
        assert_eq!(counts(&own), mine);

        let given = CoreConfig {
            save_to: Some("/given".into()),
            max_active: Some(50),
            connections: Some(60),
            speed_limit: Some(70),
            format: Some("b".into()),
            ffmpeg: Some("/given/ffmpeg".into()),
            ..bare.clone()
        };
        let mut run = with(&store, &given).await;
        let theirs = (
            PathBuf::from("/given"),
            50,
            60,
            70,
            selector("b"),
            Some(PathBuf::from("/given/ffmpeg")),
        );
        assert_eq!(counts(&run), theirs);
        assert_eq!(run.saved(), own.saved(), "they are not among the settings");
        // Also not when something else is saved, and they go on to count.
        run.change(&store, Change::Connections(9)).await.unwrap();
        run.change(&store, Change::Notify(false)).await.unwrap();
        assert_eq!(counts(&run), theirs);

        let after = with(&store, &bare).await;
        assert_eq!(counts(&after), (mine.0, 5, 9, mine.3, mine.4, mine.5));
    }

    #[tokio::test]
    async fn the_two_settings_of_an_earlier_version_are_moved_once() {
        let store = Store::in_memory().unwrap();
        store.set_setting(OLD_SPEED_LIMIT, "512000").await.unwrap();
        store.set_setting(OLD_MAX_ACTIVE, "40").await.unwrap();
        let bare = CoreConfig::new("/system");
        // A run that needs neither leaves them where they are.
        let given = CoreConfig {
            max_active: Some(1),
            speed_limit: Some(0),
            ..bare.clone()
        };
        with(&store, &given).await;
        assert_eq!(store.setting(SETTINGS).await.unwrap(), None);

        let mut found = with(&store, &bare).await;
        let limit = Limit { on: true, kbs: 500 };
        assert_eq!(found.saved().limit_download, limit);
        assert_eq!(found.max_active(), 10, "the most there can be");
        found
            .change(&store, Change::DownloadsAtOnce(2))
            .await
            .unwrap();
        let again = with(&store, &bare).await;
        assert_eq!(again.max_active(), 2, "not the old one again");
        assert_eq!(again.saved().limit_download, limit);
    }

    #[tokio::test]
    async fn a_new_database_has_no_settings_until_one_is_changed() {
        let store = Store::in_memory().unwrap();
        let mut new = with(&store, &CoreConfig::new("/system")).await;
        assert!(!new.change(&store, Change::Connections(8)).await.unwrap());
        assert_eq!(store.setting(SETTINGS).await.unwrap(), None);
        assert!(new.change(&store, Change::Connections(9)).await.unwrap());
        assert!(store.setting(SETTINGS).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn a_setting_that_cannot_be_saved_or_be_is_not_changed() {
        let store = Store::in_memory().unwrap();
        let mut own = with(&store, &CoreConfig::new("/system")).await;
        let before = own.saved().clone();
        assert!(matches!(
            own.change(&store, Change::Connections(99)).await,
            Err(CoreError::InvalidSetting(_))
        ));
        let nonsense = Quality::Selector("b[height<=".into());
        assert!(matches!(
            own.change(&store, Change::DefaultQuality(nonsense)).await,
            Err(CoreError::InvalidFormat(_))
        ));
        store.close().await;
        assert!(matches!(
            own.change(&store, Change::Connections(9)).await,
            Err(CoreError::Store(_))
        ));
        assert_eq!(*own.saved(), before);
    }

    #[tokio::test]
    async fn only_what_is_damaged_is_a_reason_for_the_defaults() {
        let store = Store::in_memory().unwrap();
        store.close().await;
        let failed = Preferences::load(&store, &CoreConfig::new("/system")).await;
        assert!(matches!(
            failed.err(),
            Some(CoreError::Store(StoreError::Closed))
        ));
    }

    #[tokio::test]
    async fn a_damaged_value_is_written_anew_by_the_next_change() {
        let store = Store::in_memory().unwrap();
        let bare = CoreConfig::new("/system");
        let quality =
            r#"{"default_quality":{"selector":"b["},"connections":"many","notify":false}"#;
        store.set_setting(SETTINGS, quality).await.unwrap();
        let mut own = with(&store, &bare).await;
        assert!(own.is_damaged);
        assert_eq!(own.saved().default_quality, Quality::Best);
        assert_eq!((own.connections(), own.saved().notify), (8, false));
        // To what it is by now.
        assert!(!own.change(&store, Change::Connections(8)).await.unwrap());
        let again = with(&store, &bare).await;
        assert!(!again.is_damaged);
        assert_eq!(again.saved(), own.saved());
    }
}
