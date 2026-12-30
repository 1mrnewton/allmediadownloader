//! Which folder the file of a job goes to, before its user has chosen what it
//! is. The answer comes from the same places as the folder itself does later:
//! the name a job is expected to have, and the rules of `crate::timetable`.
//!
//! What a job offers is in memory while it waits, so no server is asked.

use std::path::{Path, PathBuf};

use allmedia_extract::{Selector, types::PlaylistEntry};
use allmedia_store::{JobId, JobRecord};
use tokio::sync::oneshot;

use super::{
    Actor, Entry,
    timetable::{expected_name, links_of},
};
use crate::{
    Choice, CoreError, FormatPick, GoesTo, Inspection,
    choice::Offering,
    list::{checked, children},
    media::parse_selector,
    meta::JobMeta,
    pick::{Offered, Playlists},
    timetable::Sorting,
    tools::Kit,
};

/// One of the jobs that somebody asks about.
enum Asked {
    /// Its folder is certain, whatever is chosen.
    Stays(PathBuf),
    Waits(Box<Waiting>),
}

/// A job whose folder follows from what is chosen.
struct Waiting {
    rec: JobRecord,
    meta: JobMeta,
    /// The download folder it is sorted in.
    downloads: PathBuf,
    seen: Option<Offering>,
    what: What,
}

/// What would be taken for a job.
enum What {
    /// Whatever this takes.
    Selected(Selector),
    /// The formats with these ids.
    Formats(Vec<String>),
    /// These items of a list, and what is taken of each.
    Items(Vec<usize>, Selector),
}

impl Actor {
    /// Answers where the files of these jobs would go.
    pub(super) fn goes_to(
        &self,
        choices: Vec<(JobId, Choice)>,
        reply: oneshot::Sender<Result<GoesTo, CoreError>>,
    ) {
        let asked = choices
            .into_iter()
            .map(|(id, choice)| self.asked(id, choice));
        let asked = match asked.collect::<Result<Vec<_>, _>>() {
            Ok(asked) => asked,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        let sorting = self.timetable.sorting().clone();
        let tools = self.media.tools().clone();
        // A list can have thousands of items, each with formats of its own.
        tokio::task::spawn_blocking(move || {
            let kit = tools.kit_now();
            let _ = reply.send(Ok(together(&asked, &sorting, kit)));
        });
    }

    fn asked(&self, id: JobId, choice: Choice) -> Result<Asked, CoreError> {
        let entry = self.jobs.get(&id).filter(|entry| entry.removing.is_none());
        let entry = entry.ok_or(CoreError::NoSuchJob(id))?;
        let what = match choice {
            Choice::Torrent { folder, .. } => {
                let folder = folder.unwrap_or_else(|| entry.folder().to_owned());
                return Ok(Asked::Stays(folder));
            }
            Choice::Selector(text) => What::Selected(parse_selector(text.trim())?),
            Choice::Formats(ids) => What::Formats(ids),
            Choice::Items { items, selector } => {
                let selector = match selector {
                    Some(text) => parse_selector(text.trim())?,
                    None => Selector::clone(&*self.selector_of(entry).map_err(CoreError::Failed)?),
                };
                What::Items(items, selector)
            }
        };
        Ok(match (&entry.meta.sort_in, entry.awaits_choice()) {
            (Some(downloads), true) if !entry.has_begun() => {
                Asked::Waits(Box::new(Waiting::new(entry, downloads.clone(), what)))
            }
            _ => Asked::Stays(entry.folder().to_owned()),
        })
    }
}

impl Waiting {
    fn new(entry: &Entry, downloads: PathBuf, what: What) -> Self {
        Self {
            rec: entry.rec.clone(),
            meta: entry.meta.clone(),
            downloads,
            seen: entry.offer.glimpse(),
            what,
        }
    }

    /// The folders that its files go to. More than one for a single file when
    /// nobody knows yet what it is.
    fn folders(&self, sorting: &Sorting, kit: Option<&Kit>) -> Vec<PathBuf> {
        let (rec, meta) = (&self.rec, &self.meta);
        let of = |rec: &JobRecord, meta: &JobMeta| folders_of(rec, meta, sorting, &self.downloads);
        match (&self.seen, &self.what) {
            (Some(Offering::Media { info, playlists }), What::Selected(selector)) => {
                let pick = kit.and_then(|kit| {
                    let offered = Offered::new(info, kit, playlists);
                    offered.pick(selector).ok().map(|pick| pick.summary())
                });
                of(rec, &with(meta, pick))
            }
            (Some(Offering::Media { info, playlists }), What::Formats(ids)) => {
                let pick = kit.and_then(|kit| {
                    let offered = Offered::new(info, kit, playlists);
                    offered.chosen(ids.clone()).ok()
                });
                of(rec, &with(meta, pick))
            }
            (Some(Offering::File(file)), _) => {
                let name = match &**file {
                    Inspection::Plain { name, .. } => Some(name.clone()),
                    Inspection::File(file) => Some(file.name.clone()),
                    _ => None,
                };
                let meta = JobMeta {
                    found_name: name,
                    ..meta.clone()
                };
                of(rec, &meta)
            }
            (Some(Offering::List(list)), What::Items(items, selector)) => {
                let Ok(items) = checked(items.clone(), list.entries.len()) else {
                    return sorting.folders(&[], &self.downloads);
                };
                let mut folders = Vec::new();
                let jobs = children(rec, meta, list, Some(&items));
                for ((rec, meta), item) in jobs.iter().zip(items) {
                    let pick = match (list.entries.get(item), kit) {
                        (Some(PlaylistEntry::Media(info)), Some(kit)) => {
                            let playlists = Playlists::default();
                            let offered = Offered::new(info, kit, &playlists);
                            offered.pick(selector).ok().map(|pick| pick.summary())
                        }
                        _ => None,
                    };
                    add(&mut folders, of(rec, &with(meta, pick)));
                }
                folders
            }
            // Its page has not been read since the app was started. A list can
            // have items from anywhere.
            (None, What::Items(..)) => sorting.folders(&[], &self.downloads),
            // What does not go together is refused when it is chosen.
            _ => of(rec, meta),
        }
    }
}

/// The job with this format, as it will be once its page has been read.
fn with(meta: &JobMeta, pick: Option<FormatPick>) -> JobMeta {
    JobMeta {
        format: pick,
        ..meta.clone()
    }
}

/// The folder of one file, or all it can be if its kind is not known.
fn folders_of(rec: &JobRecord, meta: &JobMeta, sorting: &Sorting, to: &Path) -> Vec<PathBuf> {
    let (name, links) = (expected_name(rec, meta), links_of(rec, meta));
    let is_known = rec.filename.is_some() || meta.found_name.is_some() || meta.format.is_some();
    // The end of a link that is the name of a page says nothing.
    if is_known || sorting.category(&name, &[]).is_some() {
        return vec![sorting.folder(&name, &links, to)];
    }
    let mut folders = Vec::new();
    add(&mut folders, sorting.folders(&links, to));
    folders
}

fn add(folders: &mut Vec<PathBuf>, more: Vec<PathBuf>) {
    for folder in more {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
}

/// Where all of these go, in one answer.
fn together(asked: &[Asked], sorting: &Sorting, kit: Option<&Kit>) -> GoesTo {
    let mut folders = Vec::new();
    let mut sorted_in = Vec::new();
    for one in asked {
        match one {
            Asked::Stays(folder) => {
                add(&mut folders, vec![folder.clone()]);
                sorted_in.push(None);
            }
            Asked::Waits(job) => {
                add(&mut folders, job.folders(sorting, kit));
                sorted_in.push(Some(&job.downloads));
            }
        }
    }
    sorted_in.dedup();
    match (&*folders, &*sorted_in) {
        ([folder], _) => GoesTo::Folder(folder.clone()),
        (_, [Some(downloads)]) => GoesTo::Sorted((*downloads).clone()),
        _ => GoesTo::Several,
    }
}
