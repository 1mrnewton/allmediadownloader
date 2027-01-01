//! What the core keeps about a job beyond the store's own columns: the
//! media's title, the chosen format, the kind of the last failure. It is
//! saved as JSON in the store's `meta` column, which the store never reads.

use std::path::PathBuf;

use allmedia_extract::types::LeftOut;
use allmedia_settings::AskQuality;
use allmedia_store::JobId;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use tracing::warn;

use crate::{
    FailureFacts, FailureKind,
    caught::Caught,
    failure::DiskProblem,
    list::{Item, Member},
    saved::{FileId, FileMark, HomeId, MadeFolder},
    torrents::record::TorrentMeta,
};

/// The format a download takes, or the two.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FormatPick {
    /// Ids of the formats, as in `Format::id`: one, or a video and then the
    /// sound that is joined to it.
    pub ids: Vec<String>,
    /// A few words for a list row, such as `1080p mp4` or `audio m4a`.
    #[serde(default)]
    pub label: String,
}

/// A job's own knowledge. Every field is optional, so a job from before a
/// field existed reads as one that has not learned it yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct JobMeta {
    /// The media's title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    /// What the list this job is an item of calls it. It names the job until
    /// its own link was read, and says nothing of what that leads to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title_in_list: Option<String>,
    /// Id of the extractor that handled the link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) site: Option<String>,
    /// Link to the media's largest thumbnail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) thumbnail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) duration_ms: Option<u64>,
    /// The format the first extraction chose. Every later run takes it
    /// again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) format: Option<FormatPick>,
    /// The other videos of its page that could not be had
    /// ([`crate::JobDetails::left_out`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) left_out: Vec<LeftOut>,
    /// The job's own format selector; without one the app's default counts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) selector: Option<String>,
    /// Why the job failed. Cleared when it is tried again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) failure: Option<FailureKind>,
    /// What is known of that failure.
    #[serde(skip_serializing_if = "is_default")]
    pub(crate) facts: FailureFacts,
    /// It failed because there was no network, and goes on by itself when
    /// that is back ([`crate::JobDetails::waits_for_network`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) waits_for_network: bool,
    /// The user wants to choose the format ([`crate::Ask::Always`]) and has
    /// not done so yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) ask: bool,
    /// Whether they are asked is for the settings to say
    /// ([`crate::Ask::AsSet`]), and they have not chosen yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) ask_as_set: bool,
    /// The page has been read and the job waits for that choice. Its state
    /// is `Paused` meanwhile.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) awaiting_choice: bool,
    /// The user has chosen: `format` or `selector` is what they took.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) chosen: bool,
    /// The batch it was added with ([`crate::JobDetails::batch`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) batch: Option<u64>,
    /// The list this job is an item of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) member: Option<Member>,
    /// Which item of the page behind the job's link it downloads. `None`
    /// where the link is the item's own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) item: Option<Item>,
    /// A list behind the link is a failure ([`crate::AddRequest::expand`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) no_expand: bool,
    /// The job waits, or waited, for a choice among this many items.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) list_len: Option<usize>,
    /// The items the user took of them, chosen while the list was not in
    /// memory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) items: Option<Vec<usize>>,
    /// The job has given its name back: there was nothing in its partial
    /// file, which is gone. One that is there now is another download's.
    /// Without this mark it can be the job's own
    /// ([`crate::saved::is_own_part`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) released: bool,
    /// When its last try ended the folder of its file was not there, or its
    /// disk was not ([`crate::saved::OnDisk::Away`]). Its partial file is in
    /// there, whether or not anything of it was saved.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) away: bool,
    /// The name its file would have if that had not been taken in its folder,
    /// so that the file has another one there. For the job that goes to
    /// another folder ([`crate::CoreHandle::set_folder`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) wanted_name: Option<String>,
    /// The page the link was caught on, and which of the two the job goes
    /// for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) caught: Option<Caught>,
    /// The partial file that was made for this job, by which it is known
    /// again whatever its length.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) part: Option<FileId>,
    /// That file as the last run left it, by which a copy of it is known. `None`
    /// while a run writes to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) part_was: Option<FileMark>,
    /// The folder that file was made in. Where its disk is not connected there
    /// can be another one ([`crate::saved::OnDisk::Away`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) home: Option<HomeId>,
    /// The file as it was when the download completed. Only one like it may
    /// be deleted with the job.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) file: Option<FileMark>,
    /// The name its file would have got when its page or link was looked at
    /// before there was a place for the download, or before its time. When the
    /// file is made, the name is asked for again. A job without it, and
    /// without a file, has not been read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) found_name: Option<String>,
    /// What its user was to be asked about in that look, which found nothing
    /// to ask. The same question is no reason for another look.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) looked_for: Option<AskQuality>,
    /// The download folder as it was when the job was added, if the user has
    /// named no other one for it. The job's category says where in there, or
    /// beside it, its file goes. While the app is given a folder for one run,
    /// that one counts instead ([`crate::CoreConfig::save_to`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sort_in: Option<PathBuf>,
    /// The folders that were made for this job because its category has them,
    /// the innermost first. They go with it, unless there is something in them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) made_folders: Vec<MadeFolder>,
    /// The user has started it whatever the time is
    /// ([`crate::CoreHandle::start_now`]), and not paused it since.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) start_now: bool,
    /// It is an item of a list that the user has started like that, and not
    /// paused since. The times are nothing to it either, but it waits for a
    /// free slot: a list can have thousands of items.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) any_time: bool,
    /// The job is this torrent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) torrent: Option<TorrentMeta>,
    /// The job that had the torrent already when this one found it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) same_as: Option<JobId>,
    /// If the link leads to a torrent file, that is what is wanted
    /// ([`crate::AddRequest::open_torrent`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) keep_torrent_file: bool,
}

impl JobMeta {
    /// Whether it runs whatever the time is, because the user said so.
    pub(crate) fn is_free_of_times(&self) -> bool {
        self.start_now || self.any_time
    }

    /// The job with this format, as it will be once its page has been read.
    pub(crate) fn with_format(&self, format: Option<FormatPick>) -> Self {
        Self {
            format,
            ..self.clone()
        }
    }

    /// Reads what [`JobMeta::to_json`] wrote. Unknown fields are ignored and
    /// missing ones are empty. A field that cannot be read is empty too and
    /// logged, and so is the whole text if it is not a JSON object: a job
    /// must load whatever an older or newer version left there.
    pub(crate) fn read(id: JobId, text: Option<&str>) -> Self {
        let Some(text) = text else {
            return Self::default();
        };
        let mut map = match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                warn!(%id, "what was saved about this download isn't an object; ignoring it");
                return Self::default();
            }
            Err(e) => {
                warn!(%id, "couldn't read what was saved about this download: {e}");
                return Self::default();
            }
        };
        let mut facts: FailureFacts = field(id, &mut map, "facts").unwrap_or_default();
        // Where these numbers were before there were other facts.
        if let Some(room) = field(id, &mut map, "disk_full") {
            facts.disk.get_or_insert(DiskProblem::Full { room });
        }
        Self {
            title: field(id, &mut map, "title"),
            title_in_list: field(id, &mut map, "title_in_list"),
            site: field(id, &mut map, "site"),
            thumbnail: field(id, &mut map, "thumbnail"),
            duration_ms: field(id, &mut map, "duration_ms"),
            format: field(id, &mut map, "format"),
            left_out: field(id, &mut map, "left_out").unwrap_or_default(),
            selector: field(id, &mut map, "selector"),
            failure: field(id, &mut map, "failure"),
            facts,
            waits_for_network: field(id, &mut map, "waits_for_network").unwrap_or_default(),
            ask: field(id, &mut map, "ask").unwrap_or_default(),
            ask_as_set: field(id, &mut map, "ask_as_set").unwrap_or_default(),
            awaiting_choice: field(id, &mut map, "awaiting_choice").unwrap_or_default(),
            chosen: field(id, &mut map, "chosen").unwrap_or_default(),
            batch: field(id, &mut map, "batch"),
            member: field(id, &mut map, "member"),
            item: field(id, &mut map, "item"),
            no_expand: field(id, &mut map, "no_expand").unwrap_or_default(),
            list_len: field(id, &mut map, "list_len"),
            items: field(id, &mut map, "items"),
            released: field(id, &mut map, "released").unwrap_or_default(),
            away: field(id, &mut map, "away").unwrap_or_default(),
            wanted_name: field(id, &mut map, "wanted_name"),
            caught: field(id, &mut map, "caught"),
            part: field(id, &mut map, "part"),
            part_was: field(id, &mut map, "part_was"),
            home: field(id, &mut map, "home"),
            file: field(id, &mut map, "file"),
            found_name: field(id, &mut map, "found_name"),
            looked_for: field(id, &mut map, "looked_for"),
            sort_in: field(id, &mut map, "sort_in"),
            made_folders: field(id, &mut map, "made_folders").unwrap_or_default(),
            start_now: field(id, &mut map, "start_now").unwrap_or_default(),
            any_time: field(id, &mut map, "any_time").unwrap_or_default(),
            torrent: field(id, &mut map, "torrent"),
            same_as: field(id, &mut map, "same_as"),
            keep_torrent_file: field(id, &mut map, "keep_torrent_file").unwrap_or_default(),
        }
    }

    /// The text to save; `None` when there is nothing to keep.
    pub(crate) fn to_json(&self) -> Option<String> {
        if *self == Self::default() {
            return None;
        }
        serde_json::to_string(self).ok()
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

fn field<T: DeserializeOwned>(id: JobId, map: &mut Map<String, Value>, name: &str) -> Option<T> {
    let value = map.remove(name).filter(|v| !v.is_null())?;
    match serde_json::from_value(value) {
        Ok(v) => Some(v),
        Err(e) => {
            warn!(%id, field = name, "couldn't read a saved fact about this download: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_extract::types::LeftOutReason;
    use allmedia_torrent::InfoHash;

    use super::*;
    use crate::{
        DiskFull, SeedLimit, SeedingEnd, Settings, TorrentProblem, Unreached,
        torrents::record::Seeding,
    };

    fn read(text: &str) -> JobMeta {
        JobMeta::read(JobId::new(), Some(text))
    }

    #[test]
    fn what_is_written_is_read_back() {
        // Any file does.
        let here = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let meta = JobMeta {
            title: Some("Sunset: Part 1".into()),
            title_in_list: Some("Part 1".into()),
            site: Some("generic".into()),
            thumbnail: Some("https://i.example/t.jpg".into()),
            duration_ms: Some(61_000),
            format: Some(FormatPick {
                ids: vec!["720".into()],
                label: "720p mp4".into(),
            }),
            left_out: vec![LeftOut::new("a", 1, LeftOutReason::Protected, "no")],
            selector: Some("b[height<=720]".into()),
            failure: Some(FailureKind::FormatGone),
            facts: FailureFacts {
                status: Some(404),
                disk: Some(DiskProblem::Full {
                    room: Some(DiskFull { needed: 2, free: 1 }),
                }),
                page_not_understood: true,
                list_too_long: true,
                not_handled: Some("Photo posts".into()),
                instead: Some("open a video".into()),
                torrent: Some(TorrentProblem::DataDamaged),
                unreached: Some(Box::new(Unreached {
                    server: "https://l.example:81".into(),
                    refused: true,
                    is_proxy: true,
                })),
                cookies_sent: true,
            },
            waits_for_network: true,
            ask: true,
            ask_as_set: true,
            awaiting_choice: true,
            chosen: true,
            batch: Some(7),
            member: Some(Member {
                parent: JobId::new(),
                siblings: 2,
                root: JobId::new(),
                trail: vec!["https://l.example/a".into(), "https://l.example/b".into()],
                path: vec![7, 1],
                title: Some("B".into()),
                count: 3,
            }),
            item: Some(Item {
                id: "x-2".into(),
                index: 1,
                unclear_among: Some(3),
                counts_left_out: true,
            }),
            no_expand: true,
            list_len: Some(3),
            items: Some(vec![0, 2]),
            released: true,
            away: true,
            wanted_name: Some("clip.mp4".into()),
            caught: Some(crate::caught::example()),
            part: FileId::at(here),
            part_was: FileMark::at(here),
            home: HomeId::of(here),
            file: FileMark::at(here),
            found_name: Some("clip (HD).mp4".into()),
            looked_for: Some(AskQuality::Playlists),
            sort_in: Some("/home/ama/Downloads".into()),
            made_folders: MadeFolder::of(vec![here.parent().unwrap().into()]),
            start_now: true,
            any_time: true,
            torrent: Some(TorrentMeta {
                files: serde_json::from_str("\"-lnhp\"").unwrap(),
                sequential: true,
                seed_limit: Some(SeedLimit::of(&Settings::default())),
                download_limit: Some(5000),
                upload_limit: Some(6000),
                origins: serde_json::from_str("\"-mwf\"").unwrap(),
                is_apart: true,
                is_open: true,
                told: serde_json::from_str(r#"[[1,{"ino":5,"len":7,"modified":9}]]"#).unwrap(),
                seeding: Seeding::Over(SeedingEnd::Ratio),
                uploaded: 1,
                has: 2,
                seeded: 3,
                removing: Some(true),
                ..TorrentMeta::new(InfoHash::new([7; 20]))
            }),
            same_as: Some(JobId::new()),
            keep_torrent_file: true,
        };
        assert_eq!(meta.made_folders.len(), 1);
        assert!(meta.part.is_some() && meta.file.is_some() && meta.home.is_some());
        let text = meta.to_json().unwrap();
        assert_eq!(read(&text), meta);
    }

    #[test]
    fn nothing_known_is_stored_as_nothing() {
        assert_eq!(JobMeta::default().to_json(), None);
        assert_eq!(JobMeta::read(JobId::new(), None), JobMeta::default());
        let only_title = JobMeta {
            title: Some("t".into()),
            ..JobMeta::default()
        };
        assert_eq!(only_title.to_json().unwrap(), r#"{"title":"t"}"#);
    }

    #[test]
    fn unknown_fields_are_ignored_and_missing_ones_are_empty() {
        let meta = read(r#"{"title":"t","added_by_a_newer_version":{"x":1},"site":null}"#);
        assert_eq!(
            meta,
            JobMeta {
                title: Some("t".into()),
                ..JobMeta::default()
            }
        );
    }

    #[test]
    fn a_failure_from_before_its_facts_loads() {
        // As the versions before wrote them.
        let full = read(r#"{"failure":"disk","disk_full":{"needed":5000,"free":3800}}"#);
        assert_eq!(full.failure, Some(FailureKind::Disk));
        let room = Some(DiskFull {
            needed: 5000,
            free: 3800,
        });
        assert_eq!(full.facts.disk, Some(DiskProblem::Full { room }));
        let gone = read(r#"{"title":"t","failure":"server"}"#);
        assert_eq!(gone.failure, Some(FailureKind::Server));
        assert_eq!(gone.facts, FailureFacts::default());
    }

    #[test]
    fn facts_from_a_newer_version_load_as_far_as_they_are_known() {
        let full = DiskProblem::Full { room: None };
        for (disk, problem) in [
            (r#""worn""#, DiskProblem::Other),
            (r#"{"worn":{"x":1}}"#, DiskProblem::Other),
            ("[1]", DiskProblem::Other),
            (r#"{"full":{"room":7}}"#, full),
        ] {
            let meta = read(&format!(
                r#"{{"failure":"disk","facts":{{"status":507,"disk":{disk},"tries":3}}}}"#
            ));
            assert_eq!(meta.facts.status, Some(507), "{disk}");
            assert_eq!(meta.facts.disk, Some(problem), "{disk}");
        }
        assert_eq!(read(r#"{"facts":{"disk":null}}"#).facts.disk, None);
        let later = read(r#"{"facts":{"torrent":"from_later","status":1}}"#);
        assert_eq!(later.facts.torrent, Some(TorrentProblem::Other));
        let full = read(r#"{"facts":{"disk":{"full":{}}}}"#);
        assert_eq!(full.facts.disk, Some(DiskProblem::Full { room: None }));
    }

    #[test]
    fn unreadable_text_is_treated_as_empty() {
        assert_eq!(read("not json"), JobMeta::default());
        assert_eq!(read("[1,2]"), JobMeta::default());
        assert_eq!(read(""), JobMeta::default());
    }

    #[test]
    fn one_unreadable_field_does_not_cost_the_others() {
        let meta = read(
            r#"{"title":7,"format":{"ids":["18"]},"failure":"a_kind_from_later","selector":"b"}"#,
        );
        assert_eq!(meta.title, None);
        assert_eq!(meta.selector.as_deref(), Some("b"));
        assert_eq!(meta.failure, Some(FailureKind::Other));
        let format = meta.format.unwrap();
        assert_eq!(
            (format.ids, format.label),
            (vec!["18".to_owned()], String::new())
        );
    }
}
