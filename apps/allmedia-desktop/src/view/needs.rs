//! What a download waits for that stands still with the mark of a warning: a
//! disk with room, the network, or ffmpeg (§5.4.1). The row has a short hint,
//! and its tooltip and the details have the whole sentence.

use allmedia_core::{Conditions, DiskProblem, DiskSpace, FailureFacts, JobDetails};

use super::{
    MainView,
    model::{Row, State},
};
use crate::{cookies::SignIns, format, paths, theme::ROW_HINT_MAX_CHARS};

/// A sentence fits the pane at its default width.
const SENTENCE_MAX: usize = 100;

/// What the window knows of the machine around the downloads.
#[derive(Clone, Copy)]
pub(super) struct Surroundings<'a> {
    /// The folder of new downloads, as it is shown.
    pub(super) folder: &'a str,
    pub(super) conditions: &'a Conditions,
    pub(super) has_ffmpeg: bool,
    /// Which cookies there are for those that need a login.
    pub(super) logins: &'a SignIns,
}

impl MainView {
    pub(super) fn surroundings(&self) -> Surroundings<'_> {
        Surroundings {
            folder: &self.folder_name,
            conditions: &self.conditions,
            has_ffmpeg: self.has_ffmpeg,
            logins: &self.logins.seen,
        }
    }
}

/// How a disk that was full is now.
pub(super) struct Room {
    /// What the disk is called.
    disk: Option<String>,
    /// How much is to be freed, if anybody knows.
    missing: Option<u64>,
    /// There is enough again.
    is_back: bool,
}

impl Room {
    /// As it was when a download stopped, on a disk that nobody has named.
    pub(super) fn told(facts: &FailureFacts) -> Self {
        let room = match facts.disk {
            Some(DiskProblem::Full { room }) => room,
            _ => None,
        };
        Self {
            disk: None,
            missing: room.map(|room| room.missing()).filter(|bytes| *bytes > 0),
            is_back: false,
        }
    }

    pub(super) fn of(details: &JobDetails, conditions: &Conditions) -> Self {
        let told = Self::told(&details.facts);
        let disk = match &details.folder {
            Some(folder) => conditions.disk_of(folder),
            None => conditions.disks.iter().find(|disk| disk.is_for_new),
        };
        let Some(disk) = disk else {
            return Self {
                is_back: details.has_room,
                ..told
            };
        };
        // Files come and go: what is free now counts, and not what was when
        // the download stopped.
        let needed = match details.facts.disk {
            Some(DiskProblem::Full { room: Some(room) }) => room.needed,
            _ => 0,
        };
        Self {
            disk: called(disk, conditions),
            missing: Some(needed.saturating_sub(disk.free)).filter(|bytes| *bytes > 0),
            is_back: details.has_room,
        }
    }

    /// In the row.
    fn hint(&self) -> String {
        if self.is_back {
            return "There’s enough space again".to_owned();
        }
        let start = format!("Free up {} on ", self.space());
        let room = ROW_HINT_MAX_CHARS - start.chars().count();
        format!("{start}{}", self.disk_in(room))
    }

    pub(super) fn sentence(&self) -> String {
        if self.is_back {
            const START: &str = "There’s enough space on ";
            const END: &str = " again. Retry to go on.";
            let disk = self.disk_in(SENTENCE_MAX - START.len() - END.len());
            return format!("{START}{disk}{END}");
        }
        let start = "Not enough space on ";
        let end = format!(". Free up {}, then retry.", self.space());
        let disk = self.disk_in(SENTENCE_MAX - start.len() - end.len());
        format!("{start}{disk}{end}")
    }

    fn space(&self) -> String {
        self.missing
            .map_or_else(|| "some space".to_owned(), at_least)
    }

    fn disk_in(&self, room: usize) -> String {
        let name = self.disk.as_deref().unwrap_or("the disk");
        format::cut_to(name, room)
    }
}

impl Row {
    /// What there has to be for another try, or that it is there now.
    /// `None` for a download that waits for nothing.
    pub(super) fn hint(&self, around: &Surroundings) -> Option<String> {
        Some(match self.state() {
            State::NeedsFfmpeg if around.has_ffmpeg => "ffmpeg is there now".to_owned(),
            State::NeedsFfmpeg => "Install ffmpeg, or pick another format".to_owned(),
            State::NoNetwork => "Resumes when the connection is back".to_owned(),
            State::DiskFull => Room::of(&self.job.details, around.conditions).hint(),
            _ => return self.link_hint().map(str::to_owned),
        })
    }

    /// The sentence for a download that waits for something, where it is
    /// another than that of the failure.
    pub(super) fn need_now(&self, around: &Surroundings) -> Option<String> {
        Some(match self.state() {
            State::NeedsFfmpeg if around.has_ffmpeg => {
                "ffmpeg is there now. Retry to go on.".to_owned()
            }
            State::NoNetwork => {
                "No internet connection. This will resume when it’s back.".to_owned()
            }
            State::Failed if self.has_new_login(around) => {
                "There are cookies for this site now. Retry to use them.".to_owned()
            }
            _ => return self.link_to_do().map(str::to_owned),
        })
    }
}

/// A size to free: `340 MB`, `1.2 GB`. Rounded up, so that whoever frees as
/// much as it says has done enough.
pub(super) fn at_least(bytes: u64) -> String {
    const MB: u64 = 1 << 20;
    const UNITS: [(u64, &str); 2] = [(1 << 40, "TB"), (1 << 30, "GB")];
    for (unit, name) in UNITS {
        // 1023.5 MB would be 1024 MB: that is 1.0 GB.
        if bytes > unit - unit / 1024 {
            let tenths = (u128::from(bytes) * 10).div_ceil(u128::from(unit));
            return format!("{}.{} {name}", tenths / 10, tenths % 10);
        }
    }
    format!("{} MB", bytes.div_ceil(MB))
}

/// What a disk is called: by its name or, where disks have none and there is
/// another one, by a folder on it.
pub(super) fn called(disk: &DiskSpace, conditions: &Conditions) -> Option<String> {
    let name = disk
        .name
        .as_deref()
        .map(|name| name.replace(['\n', '\r'], " "));
    name.or_else(|| {
        let folder = disk
            .folders
            .first()
            .filter(|_| conditions.disks.len() > 1)?;
        Some(format::middle(&paths::shown(folder)))
    })
}

/// The disk that the window speaks of: the first that has less than the
/// running downloads need, or else the one new downloads go to.
pub(super) fn disk_told(conditions: &Conditions) -> Option<&DiskSpace> {
    let disks = &conditions.disks;
    let low = disks.iter().find(|disk| disk.is_low());
    low.or_else(|| disks.iter().find(|disk| disk.is_for_new))
}

#[cfg(test)]
pub(super) mod tests {
    use std::{path::PathBuf, sync::LazyLock};

    use allmedia_core::{DiskFull, FailureKind, JobId, JobState, JobView};

    use super::*;

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    /// A disk with the folder `~/Downloads` on it.
    pub(in crate::view) fn disk(name: &str, free: u64, missing: u64) -> DiskSpace {
        let mut disk = DiskSpace::default();
        disk.name = Some(name.to_owned()).filter(|name| !name.is_empty());
        disk.folders = vec![PathBuf::from("/Users/ama/Downloads")];
        disk.is_for_new = true;
        (disk.free, disk.missing) = (free, missing);
        disk
    }

    pub(in crate::view) fn conditions(
        no_network: bool,
        disks: impl Into<Vec<DiskSpace>>,
    ) -> Conditions {
        let mut conditions = Conditions::default();
        conditions.no_network = no_network;
        conditions.disks = disks.into();
        conditions
    }

    /// Files go to this folder, and nothing else is known.
    pub(in crate::view) fn only(folder: &str) -> Surroundings<'_> {
        static NOTHING: LazyLock<Conditions> = LazyLock::new(Conditions::default);
        Surroundings {
            folder,
            ..around(&NOTHING, false)
        }
    }

    fn stopped(learn: impl FnOnce(&mut JobDetails)) -> Row {
        let mut details = JobDetails::default();
        learn(&mut details);
        Row::new(JobView {
            id: JobId::new(),
            url: "https://example.com/film.mp4".to_owned(),
            name: "film.mp4".to_owned(),
            dest: None,
            state: JobState::Failed {
                reason: "technical".to_owned(),
            },
            total: Some(GB),
            downloaded: 300 * MB,
            created_at: 0,
            details,
        })
    }

    fn full(room: Option<DiskFull>, learn: impl FnOnce(&mut JobDetails)) -> Row {
        stopped(|details| {
            details.failure = Some(FailureKind::Disk);
            details.facts.disk = Some(DiskProblem::Full { room });
            learn(details);
        })
    }

    fn around(conditions: &Conditions, has_ffmpeg: bool) -> Surroundings<'_> {
        static NO_LOGINS: LazyLock<SignIns> = LazyLock::new(SignIns::default);
        Surroundings {
            logins: &NO_LOGINS,
            folder: "~/Downloads",
            conditions,
            has_ffmpeg,
        }
    }

    fn told(row: &Row, around: Surroundings<'_>) -> (String, String) {
        let sentence = row.failure_message(&around).unwrap();
        (row.hint(&around).unwrap(), sentence)
    }

    #[test]
    fn a_full_disk_says_how_much_to_free_and_where() {
        // It needs 5 GB, and there were 3 when it stopped.
        let room = Some(DiskFull {
            needed: 5 * GB,
            free: 3 * GB,
        });
        let row = full(room, |_| ());
        let hint = |disk| told(&row, around(&conditions(false, [disk]), false));
        assert_eq!(
            hint(disk("Macintosh HD", 3 * GB, 0)),
            (
                "Free up 2.0 GB on Macintosh HD".to_owned(),
                "Not enough space on Macintosh HD. Free up 2.0 GB, then retry.".to_owned()
            )
        );
        // Some has been freed since.
        let (after, _) = hint(disk("Macintosh HD", 5 * GB - 340 * MB, 0));
        assert_eq!(after, "Free up 340 MB on Macintosh HD");
        // A disk nobody has named, and none at all.
        let (nameless, sentence) = hint(disk("", 3 * GB, 0));
        assert_eq!(nameless, "Free up 2.0 GB on the disk");
        assert_eq!(
            sentence,
            "Not enough space on the disk. Free up 2.0 GB, then retry."
        );
        let nowhere = Conditions::default();
        assert_eq!(told(&row, around(&nowhere, false)).0, nameless);
        // Nobody knows how much.
        let row = full(None, |_| ());
        let one = conditions(false, [disk("Macintosh HD", GB, 0)]);
        assert_eq!(
            told(&row, around(&one, false)).0,
            "Free up some space on Macintosh HD"
        );
    }

    #[test]
    fn a_download_is_told_of_the_disk_it_is_on() {
        let room = Some(DiskFull {
            needed: 5 * GB,
            free: 0,
        });
        let row = full(room, |details| {
            details.folder = Some(PathBuf::from("/Volumes/Films/new"));
        });
        let mut films = disk("Films", GB, 0);
        films.folders = vec![PathBuf::from("/Volumes/Films/new")];
        films.is_for_new = false;
        let two = conditions(false, [disk("Macintosh HD", 0, 0), films]);
        assert_eq!(told(&row, around(&two, false)).0, "Free up 4.0 GB on Films");
    }

    #[test]
    fn a_disk_with_room_again_says_so() {
        let row = full(None, |details| details.has_room = true);
        let one = conditions(false, [disk("Macintosh HD", 9 * GB, 0)]);
        assert_eq!(
            told(&row, around(&one, false)),
            (
                "There’s enough space again".to_owned(),
                "There’s enough space on Macintosh HD again. Retry to go on.".to_owned()
            )
        );
    }

    #[test]
    fn the_network_comes_back_by_itself_and_ffmpeg_does_not() {
        let none = Conditions::default();
        let offline = stopped(|details| {
            details.failure = Some(FailureKind::Network);
            details.waits_for_network = true;
        });
        assert_eq!(
            told(&offline, around(&none, false)),
            (
                "Resumes when the connection is back".to_owned(),
                "No internet connection. This will resume when it’s back.".to_owned()
            )
        );
        let joins = stopped(|details| details.failure = Some(FailureKind::NeedsFfmpeg));
        let (hint, sentence) = told(&joins, around(&none, false));
        assert_eq!(hint, "Install ffmpeg, or pick another format");
        assert!(sentence.starts_with("Needs ffmpeg to join"), "{sentence}");
        let (hint, sentence) = told(&joins, around(&none, true));
        assert_eq!(hint, "ffmpeg is there now");
        assert_eq!(sentence, "ffmpeg is there now. Retry to go on.");
        // One that has failed for good waits for nothing.
        let gone = stopped(|details| details.failure = Some(FailureKind::NotFound));
        assert_eq!(gone.hint(&around(&none, false)), None);
    }

    #[test]
    fn every_hint_fits_the_row_and_every_sentence_the_pane() {
        let long = "Grandmother’s photos and films of 1998\nto 2026 ".repeat(3);
        for missing in [1, 1023 * MB, 999 * GB, 9 << 40] {
            for name in [long.as_str(), "Macintosh HD", ""] {
                for is_back in [false, true] {
                    let room = Some(DiskFull {
                        needed: missing,
                        free: 0,
                    });
                    let row = full(room, |details| details.has_room = is_back);
                    let one = conditions(false, [disk(name, 0, 0)]);
                    let (hint, sentence) = told(&row, around(&one, false));
                    assert!(hint.chars().count() <= ROW_HINT_MAX_CHARS, "{hint}");
                    assert!(sentence.chars().count() <= SENTENCE_MAX, "{sentence}");
                    assert!(!hint.contains('\n') && !sentence.contains('\n'));
                }
            }
        }
    }

    #[test]
    fn a_size_to_free_is_rounded_up() {
        for (missing, space) in [
            // To the safe side: a little more is no harm.
            (1, "1 MB"),
            (340 * MB, "340 MB"),
            (340 * MB + 1, "341 MB"),
            (1023 * MB, "1023 MB"),
            (1023 * MB + 1, "1.0 GB"),
            (1024 * MB, "1.0 GB"),
            (1024 * MB + 1, "1.1 GB"),
            (3 << 40, "3.0 TB"),
        ] {
            assert_eq!(at_least(missing), space);
        }
    }

    #[test]
    fn the_disk_that_is_low_is_told_of_first() {
        let home = disk("Macintosh HD", 212 * GB, 0);
        let mut films = disk("Films", GB, 0);
        films.is_for_new = false;
        let name = |disks: &[DiskSpace]| {
            let all = conditions(false, disks);
            disk_told(&all).and_then(|disk| disk.name.clone())
        };
        assert_eq!(name(&[]), None);
        assert_eq!(name(&[films.clone()]), None);
        assert_eq!(
            name(&[films.clone(), home.clone()]).unwrap(),
            "Macintosh HD"
        );
        films.missing = 1;
        assert_eq!(name(&[home, films]).unwrap(), "Films");
    }

    #[test]
    fn a_disk_without_a_name_is_called_by_a_folder_if_there_is_another() {
        let mut films = disk("", GB, 0);
        films.folders = vec![PathBuf::from("/srv/films")];
        let called = |disks: &[DiskSpace]| {
            let all = conditions(false, disks);
            called(&all.disks[0], &all)
        };
        assert_eq!(called(&[films.clone()]), None);
        let both = [films, disk("", GB, 0)];
        assert_eq!(called(&both).unwrap(), "/srv/films");
    }
}
