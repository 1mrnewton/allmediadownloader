//! Links that lead to several items: which jobs take the place of the one
//! that found the list, how far lists inside lists are followed, and what a
//! restart makes of a replacement that was cut off.
//!
//! Nothing here touches the actor's state; `actor::expand` does.

use std::collections::{HashMap, HashSet};

use allmedia_extract::types::{MediaInfo, Playlist, PlaylistEntry};
use allmedia_net::Url;
use allmedia_store::{JobId, JobRecord};
use serde::{Deserialize, Serialize};

use crate::{CoreError, Failure, FailureKind, media::Facts, meta::JobMeta};

/// How many lists deep a link is followed: the list behind it, the lists in
/// that, and the lists in those.
const MAX_DEPTH: usize = 3;

/// The most jobs one link can become, however its lists are nested.
pub(crate) const MAX_JOBS: usize = 10_000;

/// Where a job comes from that is an item of a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Member {
    /// The job whose place this one and its siblings took.
    pub(crate) parent: JobId,
    /// How many jobs took that place, this one included.
    pub(crate) siblings: usize,
    /// The job the user added, with which it all began.
    pub(crate) root: JobId,
    /// The links of the lists on the way down, the user's first.
    pub(crate) trail: Vec<String>,
    /// The place in each of those lists, counted from 0.
    pub(crate) path: Vec<usize>,
    /// The title of the last of them.
    #[serde(default)]
    pub(crate) title: Option<String>,
    /// How many items that one has.
    pub(crate) count: usize,
}

/// An item that has no link of its own, such as one video of a post.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Item {
    /// `MediaInfo::id`.
    pub(crate) id: String,
    /// Its place in the list: decides between items of the same id, and for
    /// one without any.
    pub(crate) index: usize,
}

impl Item {
    /// Whether this can be the item's media, going by its id.
    pub(crate) fn is(&self, info: &MediaInfo) -> bool {
        self.id == info.id
    }

    /// The item as `list` has it now. Something else is never taken for it:
    /// where the id is on no item, or on several and none is at the old
    /// place, there is no telling.
    pub(crate) fn take_from(&self, list: Playlist) -> Option<Box<MediaInfo>> {
        let mut same: Vec<_> = list
            .entries
            .into_iter()
            .enumerate()
            .filter_map(|(index, entry)| match entry {
                PlaylistEntry::Media(info) if self.is(&info) => Some((index, info)),
                _ => None,
            })
            .collect();
        let at = if same.len() == 1 && !self.id.is_empty() {
            0
        } else {
            same.iter().position(|(index, _)| *index == self.index)?
        };
        Some(same.swap_remove(at).1)
    }
}

/// The failure of a job whose [`Item`] is not behind its link any more.
pub(crate) fn item_gone() -> Failure {
    Failure::new(
        FailureKind::NotFound,
        "this item is no longer in the post or list it came from",
    )
}

/// `3 items`.
fn items(n: usize) -> String {
    match n {
        1 => "1 item".into(),
        n => format!("{n} items"),
    }
}

/// The failure of a download that is to be one file and found a list.
pub(crate) fn not_expanded(list: &Playlist) -> Failure {
    let holds = items(list.entries.len());
    let have_links = list
        .entries
        .iter()
        .all(|entry| matches!(entry, PlaylistEntry::Url { .. }));
    let words = if have_links {
        format!("this link holds {holds}, and each can be downloaded by its own link")
    } else {
        // The videos of one post may have nothing but the post's link.
        format!(
            "this link holds {holds}, and only one can be downloaded here at a time; \
             use the link of a single item"
        )
    };
    Failure::new(FailureKind::Unsupported, words)
}

/// The failure of a list without anything in it.
pub(crate) fn empty() -> Failure {
    Failure::new(FailureKind::NoMedia, "there is nothing in this list")
}

/// The failure of a job that has its file, or a part of it, and whose link
/// is a list by now.
pub(crate) fn became_list(list: &Playlist) -> Failure {
    let holds = items(list.entries.len());
    Failure::new(
        FailureKind::FileChanged,
        format!("the link now holds {holds} instead of the file this download began with"),
    )
}

/// The failure of a job whose choice does not go with what the link is now.
pub(crate) fn choose_again(what: &str) -> Failure {
    Failure::new(
        FailureKind::NotFound,
        format!("{what}; try again to choose anew"),
    )
}

/// The user's choice of items from a list of `count`, in the list's order
/// and each of them once.
pub(crate) fn checked(mut chosen: Vec<usize>, count: usize) -> Result<Vec<usize>, CoreError> {
    chosen.sort_unstable();
    chosen.dedup();
    let refuse = |why| Err(CoreError::InvalidItems(why));
    match chosen.last() {
        None => refuse("choose at least one item".into()),
        Some(last) if *last >= count => refuse(format!(
            "there is no item {}: the list has {}",
            last.saturating_add(1),
            items(count)
        )),
        Some(_) if chosen.len() > MAX_JOBS => {
            refuse(format!("choose no more than {MAX_JOBS} items"))
        }
        Some(_) => Ok(chosen),
    }
}

/// Whether the list a job found may be expanded into `adding` jobs. `others`
/// is how many jobs besides this one its root link has become.
pub(crate) fn may_expand(
    url: &str,
    member: Option<&Member>,
    adding: usize,
    others: usize,
) -> Result<(), Failure> {
    let refuse = |why: String| Err(Failure::new(FailureKind::Unsupported, why));
    let trail = member.map_or(&[][..], |member| &member.trail);
    if trail.iter().any(|link| link == url) {
        return refuse("this list contains itself, so it is not followed again".into());
    }
    if trail.len() >= MAX_DEPTH {
        return refuse(format!(
            "this is a list inside of {MAX_DEPTH} others, and lists are not followed deeper"
        ));
    }
    if others + adding > MAX_JOBS {
        return refuse(format!(
            "this list has {}, and one link can't become more than {MAX_JOBS} downloads",
            items(adding)
        ));
    }
    Ok(())
}

/// The jobs that take the place of the job `rec`, one for each entry of
/// `list` or for the `chosen` ones.
///
/// They have its folder, connections and format selector, and its time, so
/// that they stand in its place after a restart too ([`order_key`]). Its
/// headers go only where the link they came with leads: to entries on the
/// same origin. The user's filename can only be that of a single file.
pub(crate) fn children(
    rec: &JobRecord,
    meta: &JobMeta,
    list: &Playlist,
    chosen: Option<&[usize]>,
) -> Vec<(JobRecord, JobMeta)> {
    let origin = Url::parse(&rec.url).ok().map(|url| url.origin());
    let is_chosen = |index: &usize| chosen.is_none_or(|c| c.binary_search(index).is_ok());
    let siblings = chosen.map_or(list.entries.len(), <[_]>::len);
    let title = list.title.as_deref().map(str::trim);
    let title = title.filter(|t| !t.is_empty()).map(str::to_owned);
    let (root, mut trail, path) = match &meta.member {
        Some(m) => (m.root, m.trail.clone(), m.path.clone()),
        None => (rec.id, Vec::new(), Vec::new()),
    };
    trail.push(rec.url.clone());

    let entries = list.entries.iter().enumerate();
    let taken = entries.filter(|(index, _)| is_chosen(index));
    let child = |(index, entry): (usize, &PlaylistEntry)| {
        let mut path = path.clone();
        path.push(index);
        let mut child = JobMeta {
            selector: meta.selector.clone(),
            member: Some(Member {
                parent: rec.id,
                siblings,
                root,
                trail: trail.clone(),
                path,
                title: title.clone(),
                count: list.entries.len(),
            }),
            ..JobMeta::default()
        };
        let (url, is_same_origin) = match entry {
            PlaylistEntry::Url { url } => (url.as_str(), Some(url.origin()) == origin),
            PlaylistEntry::Media(info) => {
                let id = info.id.clone();
                child.item = Some(Item { id, index });
                let facts = Facts::of(info);
                child.title = facts.title;
                child.site = Some(facts.site);
                child.thumbnail = facts.thumbnail;
                child.duration_ms = facts.duration_ms;
                (rec.url.as_str(), true)
            }
        };
        let mut job = JobRecord::new(url, &rec.dir);
        job.created_at = rec.created_at;
        job.connections = rec.connections;
        if is_same_origin {
            job.headers.clone_from(&rec.headers);
        }
        if siblings == 1 {
            job.filename.clone_from(&rec.filename);
        }
        job.meta = child.to_json();
        (job, child)
    };
    taken.map(child).collect()
}

/// What sorts the jobs of a loaded database into the order they had in
/// memory. The items of a list have the time of the job they replaced, and
/// stand where that one stood.
pub(crate) fn order_key(rec: &JobRecord, meta: &JobMeta) -> (i64, JobId, Vec<usize>) {
    match &meta.member {
        Some(m) => (rec.created_at, m.root, m.path.clone()),
        None => (rec.created_at, rec.id, Vec::new()),
    }
}

/// The rows a replacement left that was cut off: see `actor::expand` for the
/// order in which it writes. Where all the items of a list are there, the
/// job they replace is what is left over; where some are missing, they are,
/// and the job finds its list again.
pub(crate) fn leftovers(jobs: &[(JobRecord, JobMeta)]) -> HashSet<JobId> {
    let there: HashSet<JobId> = jobs.iter().map(|(rec, _)| rec.id).collect();
    let mut unfinished: HashMap<JobId, (usize, Vec<JobId>)> = HashMap::new();
    for (rec, meta) in jobs {
        if let Some(m) = meta.member.as_ref().filter(|m| there.contains(&m.parent)) {
            let (siblings, ids) = unfinished.entry(m.parent).or_default();
            *siblings = m.siblings;
            ids.push(rec.id);
        }
    }
    let mut left = HashSet::new();
    for (parent, (siblings, ids)) in unfinished {
        if ids.len() < siblings {
            left.extend(ids);
        } else {
            left.insert(parent);
        }
    }
    left
}
