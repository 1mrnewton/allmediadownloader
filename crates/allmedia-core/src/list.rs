//! Links that lead to several items: which jobs take the place of the one
//! that found the list, how far lists inside lists are followed, and what a
//! restart makes of a replacement that was cut off.
//!
//! Nothing here touches the actor's state; `actor::expand` does.

use std::collections::{HashMap, HashSet};

use allmedia_extract::types::{LeftOut, LeftOutReason, MediaInfo, Playlist, PlaylistEntry};
use allmedia_net::Url;
use allmedia_store::{JobId, JobRecord};
use serde::{Deserialize, Serialize};

use crate::{
    CoreError, Failure, FailureFacts, FailureKind, caught::of_item, media::Facts, meta::JobMeta,
};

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
    /// Its place in the list, counted from 0.
    pub(crate) index: usize,
    /// How many items the list had, if the id does not tell which of them
    /// this is: it was empty, or on several. `None` where it does.
    #[serde(default)]
    pub(crate) unclear_among: Option<usize>,
    /// Whether the two count the items that could not be had, as
    /// [`LeftOut::index`] does. Those of older versions do not, nor do they
    /// tell whether there were any.
    #[serde(default)]
    pub(crate) counts_left_out: bool,
}

impl Item {
    /// The entry at `index` of `list`, to be found there again. `None` for
    /// one with a link of its own.
    pub(crate) fn at(list: &Playlist, index: usize) -> Option<Self> {
        let PlaylistEntry::Media(info) = list.entries.get(index)? else {
            return None;
        };
        let is_same = |entry: &&PlaylistEntry| matches!(entry, PlaylistEntry::Media(other) if other.id == info.id);
        let had = list.entries.iter().filter(is_same).count();
        let not = list.left_out.iter().filter(|item| item.id == info.id);
        let is_clear = !info.id.is_empty() && had + not.count() == 1;
        let whole = list.entries.len() + list.left_out.len();
        Some(Self {
            id: info.id.clone(),
            index: *places(list.entries.len(), &list.left_out).get(index)?,
            unclear_among: (!is_clear).then_some(whole),
            counts_left_out: true,
        })
    }

    /// The item of a page that has a single media now: a post can lose items
    /// until one is left, and says what became of the others. For that one
    /// it is no news: a job for an item was chosen among all of them.
    pub(crate) fn find_beside(&self, mut last: Box<MediaInfo>) -> Result<Box<MediaInfo>, Failure> {
        let left_out = std::mem::take(&mut last.left_out);
        self.find(vec![PlaylistEntry::Media(last)], &left_out)
    }

    /// The item as the page has it now; `entries` are those of its list, or
    /// the one media that is left, and `left_out` what could not be had of
    /// it. Something else is never taken for it.
    ///
    /// An id that was the item's alone finds it wherever it is now. Any
    /// other says nothing, so the place has to, and it can only while the
    /// list is as long as it was: when an entry goes, those behind it move
    /// up, and the last one with the id need not be this one.
    pub(crate) fn find(
        &self,
        mut entries: Vec<PlaylistEntry>,
        left_out: &[LeftOut],
    ) -> Result<Box<MediaInfo>, Failure> {
        let is_it = |entry: &PlaylistEntry| matches!(entry, PlaylistEntry::Media(info) if info.id == self.id);
        let places = places(entries.len(), left_out);
        let had = places.iter().zip(&entries);
        let had = had.filter(|(_, entry)| is_it(entry));
        let had = had.map(|(place, _)| *place);
        let not = left_out.iter().filter(|item| item.id == self.id);
        // Where in the whole list something has its id.
        let same: Vec<usize> = had.chain(not.map(|item| item.index)).collect();

        let is_as_long = self
            .unclear_among
            .is_none_or(|count| count == entries.len() + left_out.len());
        let place = match (self.unclear_among, &same[..]) {
            (None, [only]) => Some(*only),
            _ if !is_as_long => None,
            // Nobody can tell what was at that place in the whole list.
            _ if !self.counts_left_out && !left_out.is_empty() => None,
            _ => Some(self.index).filter(|place| same.contains(place)),
        };
        let place = place.ok_or_else(item_gone)?;
        if let Some(why) = left_out.iter().find(|item| item.index == place) {
            return Err(not_had(why));
        }
        let at = places.binary_search(&place).map_err(|_| item_gone())?;
        match entries.swap_remove(at) {
            PlaylistEntry::Media(info) => Ok(info),
            PlaylistEntry::Url { .. } => Err(item_gone()),
        }
    }
}

/// The place in the whole list of each of the `entries` that could be had.
fn places(entries: usize, left_out: &[LeftOut]) -> Vec<usize> {
    let taken: HashSet<usize> = left_out.iter().map(|item| item.index).collect();
    let free = (0..).filter(|place| !taken.contains(place));
    free.take(entries).collect()
}

/// The failure of a job whose [`Item`] is still in its list, but could not be
/// had this time.
fn not_had(item: &LeftOut) -> Failure {
    let kind = match item.reason {
        LeftOutReason::Protected => FailureKind::Drm,
        LeftOutReason::NoAnswer => FailureKind::Network,
        LeftOutReason::ServerError => FailureKind::Server,
        LeftOutReason::Refused => FailureKind::Refused,
        LeftOutReason::Gone => FailureKind::NotFound,
        _ => FailureKind::Other,
    };
    Failure::new(kind, &item.message)
}

/// Why none of the items of `list` could be had. `None` if one could, or if
/// there are none. That one is protected says more than what became of the
/// others.
pub(crate) fn none_had(list: &Playlist) -> Option<Failure> {
    if !list.entries.is_empty() {
        return None;
    }
    let is_protected = |item: &&LeftOut| item.reason == LeftOutReason::Protected;
    let mut items = list.left_out.iter();
    let why = items.clone().find(is_protected).or_else(|| items.next())?;
    Some(not_had(why))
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
        // The videos of one post may have none but the post's.
        format!(
            "this link holds {holds}, but only one can be downloaded this way; \
             use an item's own link, if it has one"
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
        Some(_) if chosen.len() > MAX_JOBS => Err(CoreError::TooManyItems { max: MAX_JOBS }),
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
        let words = format!(
            "this list has {}, and one link can't become more than {MAX_JOBS} downloads",
            items(adding)
        );
        return Err(
            Failure::new(FailureKind::Unsupported, words).with(FailureFacts {
                list_too_long: true,
                ..FailureFacts::default()
            }),
        );
    }
    Ok(())
}

/// The jobs that take the place of the job `rec`, one for each entry of
/// `list` or for the `chosen` ones.
///
/// They have its folder, connections and format selector, and its time, so
/// that they stand in its place after a restart too ([`order_key`]). If the
/// user started it whatever the time is, that goes for them as well. Its
/// headers go only where the link they came with leads: to entries on the
/// same origin. The user's filename can only be that of a single file. Each is
/// called what the list calls it until its own link was read.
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
    let mut with_id: HashMap<&str, usize> = HashMap::new();
    for entry in &list.entries {
        if let PlaylistEntry::Media(info) = entry {
            *with_id.entry(&info.id).or_default() += 1;
        }
    }
    for item in &list.left_out {
        *with_id.entry(&item.id).or_default() += 1;
    }
    let places = places(list.entries.len(), &list.left_out);
    let whole = list.entries.len() + list.left_out.len();

    let entries = list.entries.iter().enumerate();
    let taken = entries.filter(|(index, _)| is_chosen(index));
    let child = |(index, entry): (usize, &PlaylistEntry)| {
        let mut path = path.clone();
        path.push(index);
        let mut child = JobMeta {
            selector: meta.selector.clone(),
            sort_in: meta.sort_in.clone(),
            any_time: meta.is_free_of_times(),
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
            PlaylistEntry::Url { url, title, .. } => {
                child.title_in_list.clone_from(title);
                (url.as_str(), Some(url.origin()) == origin)
            }
            PlaylistEntry::Media(info) => {
                let is_clear = !info.id.is_empty() && with_id[info.id.as_str()] == 1;
                child.item = Some(Item {
                    id: info.id.clone(),
                    index: places[index],
                    unclear_among: (!is_clear).then_some(whole),
                    counts_left_out: true,
                });
                child.caught = of_item(meta);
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
        job.queue = rec.queue;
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

/// A replacement that was cut off: the job is there still, and so are rows
/// of the jobs that were to take its place. See `actor::expand` for the order
/// in which it writes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CutOff {
    pub(crate) parent: JobId,
    pub(crate) children: Vec<JobId>,
    /// All of the new jobs are there, and only the old one was to go.
    pub(crate) is_whole: bool,
}

pub(crate) fn cut_off(jobs: &[(JobRecord, JobMeta)]) -> Vec<CutOff> {
    let there: HashSet<JobId> = jobs.iter().map(|(rec, _)| rec.id).collect();
    let mut found: HashMap<JobId, CutOff> = HashMap::new();
    for (rec, meta) in jobs {
        if let Some(m) = meta.member.as_ref().filter(|m| there.contains(&m.parent)) {
            let cut = found.entry(m.parent).or_insert_with(|| CutOff {
                parent: m.parent,
                children: Vec::new(),
                is_whole: false,
            });
            cut.children.push(rec.id);
            cut.is_whole = cut.children.len() == m.siblings;
        }
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use allmedia_extract::types::Headers;

    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn info(id: &str, title: &str) -> PlaylistEntry {
        PlaylistEntry::Media(Box::new(MediaInfo {
            extractor: "site".into(),
            id: id.into(),
            title: title.into(),
            webpage_url: url("https://site.example/p"),
            uploader: None,
            description: None,
            timestamp: None,
            duration_ms: Some(7),
            thumbnails: vec![],
            formats: vec![],
            subtitles: vec![],
            http_headers: Headers::new(),
            drm: false,
            is_live: false,
            left_out: vec![],
        }))
    }

    fn link(text: &str) -> PlaylistEntry {
        PlaylistEntry::link(url(text))
    }

    fn list(entries: Vec<PlaylistEntry>) -> Playlist {
        Playlist {
            extractor: "site".into(),
            id: "p".into(),
            title: Some("  ".into()),
            webpage_url: url("https://site.example/p"),
            entries,
            left_out: vec![],
        }
    }

    /// The titles `now` has for the items that a list `then` became.
    fn found(then: &[PlaylistEntry], now: &[PlaylistEntry]) -> Vec<Option<String>> {
        let rec = JobRecord::new("https://site.example/p", "/d");
        let new = children(&rec, &JobMeta::default(), &list(then.to_vec()), None);
        let items = new.into_iter().filter_map(|(_, meta)| meta.item);
        items
            .map(|item| item.find(now.to_vec(), &[]).ok().map(|info| info.title))
            .collect()
    }

    /// The title that the item with this id, or else at this place among
    /// `count`, has in `now`, or what it fails with.
    fn found_or_why(
        id: &str,
        place: Option<(usize, usize)>,
        now: Vec<PlaylistEntry>,
        left_out: &[LeftOut],
    ) -> Result<String, FailureKind> {
        let item = Item {
            id: id.into(),
            index: place.map_or(7, |(index, _)| index),
            unclear_among: place.map(|(_, count)| count),
            counts_left_out: true,
        };
        let found = item.find(now, left_out);
        found.map(|info| info.title).map_err(|e| e.kind)
    }

    #[test]
    fn an_item_that_was_left_out_says_why() {
        let now = || vec![info("a", "A"), info("c", "C")];
        for (reason, kind) in [
            (LeftOutReason::Protected, FailureKind::Drm),
            (LeftOutReason::NoAnswer, FailureKind::Network),
            (LeftOutReason::ServerError, FailureKind::Server),
            (LeftOutReason::Refused, FailureKind::Refused),
            (LeftOutReason::Gone, FailureKind::NotFound),
            (LeftOutReason::Other, FailureKind::Other),
        ] {
            let out = [LeftOut::new("b", 1, reason, "the words for it")];
            assert_eq!(found_or_why("b", None, now(), &out), Err(kind));
            assert_eq!(found_or_why("a", None, now(), &out), Ok("A".into()));
            let gone = Err(FailureKind::NotFound);
            assert_eq!(found_or_why("d", None, now(), &out), gone);
            assert_eq!(not_had(&out[0]).message, "the words for it");
        }
    }

    /// A page that had several videos and has one now is that video.
    #[test]
    fn the_last_one_of_a_page_knows_what_became_of_the_others() {
        let find = |id: &str| {
            let PlaylistEntry::Media(mut last) = info("a", "A") else {
                unreachable!("made as a media");
            };
            last.left_out = vec![LeftOut::new("b", 0, LeftOutReason::Protected, "DRM")];
            let item = Item {
                id: id.into(),
                index: 7,
                unclear_among: None,
                counts_left_out: true,
            };
            item.find_beside(last)
        };
        assert_eq!(find("b").unwrap_err().kind, FailureKind::Drm);
        assert_eq!(find("c").unwrap_err().kind, FailureKind::NotFound);
        // It is one of several that were chosen among, and has nothing to say.
        let last = find("a").unwrap();
        assert_eq!((&*last.title, &*last.left_out), ("A", &[][..]));
    }

    #[test]
    fn an_item_without_an_id_of_its_own_is_left_out_by_its_place() {
        let now = || vec![info("p", "one"), info("p", "three")];
        let out = [LeftOut::new("p", 1, LeftOutReason::Refused, "no")];
        let of_three = |place| found_or_why("p", Some((place, 3)), now(), &out);
        assert_eq!(of_three(0), Ok("one".into()));
        assert_eq!(of_three(1), Err(FailureKind::Refused));
        assert_eq!(of_three(2), Ok("three".into()));
        // The list had another length: which is which, nobody can tell.
        for place in 0..4 {
            let found = found_or_why("p", Some((place, 4)), now(), &out);
            assert_eq!(found, Err(FailureKind::NotFound), "{place}");
        }
    }

    /// Something is left out in both looks at a list of four, and not the
    /// same: what could be had is as many each time, and not the same.
    #[test]
    fn what_was_left_out_at_first_counts_too() {
        let titles = ["one", "two", "three", "four"];
        for id in ["p", ""] {
            let look = |without: usize| {
                let mut all = titles.map(|title| info(id, title)).to_vec();
                all.remove(without);
                let out = LeftOut::new(id, without, LeftOutReason::NoAnswer, "no");
                Playlist {
                    left_out: vec![out],
                    ..list(all)
                }
            };
            let rec = JobRecord::new("https://site.example/p", "/d");
            for first in 0..4 {
                let new = children(&rec, &JobMeta::default(), &look(first), None);
                let items: Vec<Item> = new.into_iter().filter_map(|(_, meta)| meta.item).collect();
                let then = (0..4).filter(|place| *place != first);
                for (item, place) in items.iter().zip(then) {
                    for next in 0..4 {
                        let now = look(next);
                        let found = item.find(now.entries, &now.left_out);
                        let found = found.map(|info| info.title).map_err(|e| e.kind);
                        let wanted = match place == next {
                            true => Err(FailureKind::Network),
                            false => Ok(titles[place].to_owned()),
                        };
                        assert_eq!(found, wanted, "{id:?}: {first}, {next}, {place}");
                    }
                    let all = titles.map(|title| info(id, title)).to_vec();
                    assert_eq!(item.find(all, &[]).unwrap().title, titles[place]);
                    // One is gone for good, or is only not told of.
                    let now = look(first).entries;
                    assert_eq!(item.find(now, &[]).unwrap_err().kind, FailureKind::NotFound);
                }
            }
        }
    }

    #[test]
    fn an_id_that_is_shared_with_one_left_out_is_no_id_of_its_own() {
        let out = vec![LeftOut::new("p", 0, LeftOutReason::NoAnswer, "no")];
        let first = Playlist {
            left_out: out.clone(),
            ..list(vec![info("p", "two")])
        };
        let rec = JobRecord::new("https://site.example/p", "/d");
        let new = children(&rec, &JobMeta::default(), &first, None);
        let item = new[0].1.item.clone().unwrap();
        assert_eq!((item.index, item.unclear_among), (1, Some(2)));
        let both = vec![info("p", "one"), info("p", "two")];
        assert_eq!(item.find(both, &[]).unwrap().title, "two");
        let other = item.find(vec![info("p", "one")], &[]).unwrap_err();
        assert_eq!(other.kind, FailureKind::NotFound);
    }

    /// Its place and the length are without what was left out, if anything
    /// was: it did not say.
    #[test]
    fn an_item_of_an_older_version_does_not_go_by_a_place_it_cannot_know() {
        let old = r#"{"id":"p","index":1,"unclear_among":2}"#;
        let item: Item = serde_json::from_str(old).unwrap();
        let now = || vec![info("p", "one"), info("p", "two")];
        assert_eq!(item.find(now(), &[]).unwrap().title, "two");
        for place in 0..3 {
            let out = [LeftOut::new("p", place, LeftOutReason::NoAnswer, "no")];
            let why = item.find(now(), &out).unwrap_err();
            assert_eq!(why.kind, FailureKind::NotFound, "{place}");
            let why = item.find(now()[..1].to_vec(), &out).unwrap_err();
            assert_eq!(why.kind, FailureKind::NotFound, "{place}");
        }
        // Its own id is enough.
        let old = r#"{"id":"b","index":1}"#;
        let item: Item = serde_json::from_str(old).unwrap();
        let out = [LeftOut::new("p", 0, LeftOutReason::NoAnswer, "no")];
        let now = vec![info("a", "A"), info("b", "B")];
        assert_eq!(item.find(now, &out).unwrap().title, "B");
    }

    #[test]
    fn an_item_with_an_id_of_its_own_is_found_wherever_it_is() {
        let then = [info("a", "A"), info("b", "B"), info("c", "C")];
        let some = |title: &str| Some(title.to_owned());
        assert_eq!(found(&then, &then), [some("A"), some("B"), some("C")]);
        let moved = [
            link("https://site.example/1"),
            info("c", "C"),
            info("a", "A"),
        ];
        assert_eq!(found(&then, &moved), [some("A"), None, some("C")]);
        assert_eq!(found(&then, &[info("b", "B")]), [None, some("B"), None]);
        assert_eq!(found(&then, &[]), [None, None, None]);
        // The id is on two by now: the one at the old place, or neither.
        let twice = [info("a", "A"), info("a", "D"), info("b", "B")];
        assert_eq!(found(&then, &twice), [some("A"), some("B"), None]);
        assert_eq!(found(&then[1..], &twice[..2]), [None, None]);
        let twice = [info("c", "C"), info("a", "A"), info("a", "D")];
        assert_eq!(found(&then, &twice), [None, None, some("C")]);
    }

    #[test]
    fn an_item_without_an_id_of_its_own_is_found_by_its_place_in_the_same_list() {
        let some = |title: &str| Some(title.to_owned());
        for id in ["p", ""] {
            let then = [info(id, "one"), info(id, "two"), info("q", "three")];
            assert_eq!(
                found(&then, &then),
                [some("one"), some("two"), some("three")],
                "{id:?}"
            );
            // One is gone: which, nobody can tell.
            assert_eq!(found(&then, &then[1..]), [None, None, some("three")]);
            assert_eq!(found(&then[..2], &then[1..2]), [None, None], "{id:?}");
            // As many as before, but something else at the first place.
            let other = [info("q", "three"), info(id, "two"), info("r", "four")];
            assert_eq!(found(&then, &other), [None, some("two"), some("three")]);
        }
        // An empty id tells nothing even where only one is empty.
        let then = [info("", "one"), info("q", "two")];
        assert_eq!(found(&then, &[info("", "new")]), [None, None]);
    }

    #[test]
    fn a_choice_is_put_in_order_and_checked() {
        assert_eq!(checked(vec![2, 0, 2], 3).unwrap(), [0, 2]);
        for (bad, words) in [
            (vec![], "choose at least one item"),
            (vec![0, 3], "there is no item 4: the list has 3 items"),
            (vec![usize::MAX], "the list has 3 items"),
        ] {
            let Err(CoreError::InvalidItems(why)) = checked(bad, 3) else {
                panic!("{words}");
            };
            assert!(why.contains(words), "{why}");
        }
        assert!(matches!(
            checked((0..=MAX_JOBS).collect(), MAX_JOBS + 1),
            Err(CoreError::TooManyItems { max: MAX_JOBS })
        ));
        assert!(checked((0..MAX_JOBS).collect(), MAX_JOBS + 1).is_ok());
    }

    #[test]
    fn one_link_becomes_no_more_than_so_many_jobs() {
        let page = "https://site.example/p";
        assert_eq!(may_expand(page, None, MAX_JOBS, 0), Ok(()));
        let refused = may_expand(page, None, MAX_JOBS + 1, 0).unwrap_err();
        assert_eq!(refused.kind, FailureKind::Unsupported);
        assert!(refused.facts.list_too_long);
        assert_eq!(
            refused.message,
            "this list has 10001 items, and one link can't become more than 10000 downloads"
        );
        assert!(may_expand(page, None, 10, MAX_JOBS - 10).is_ok());
        assert!(may_expand(page, None, 10, MAX_JOBS - 9).is_err());
    }

    #[test]
    fn the_new_jobs_keep_what_the_old_one_was_added_with() {
        let mut rec = JobRecord::new("https://site.example/p", "/d");
        rec.headers = vec![("Cookie".into(), "a=1".into())];
        rec.connections = 3;
        rec.created_at = 5;
        rec.filename = Some("mine.mp4".into());
        let meta = JobMeta {
            selector: Some("b".into()),
            list_len: Some(5),
            title: Some("the list's own".into()),
            ..JobMeta::default()
        };
        let list = list(vec![
            link("https://site.example/1"),
            link("https://cdn.example/2"),
            link("http://site.example/3"),
            link("https://site.example:8443/4"),
            info("x", " Clip "),
        ]);
        let new = children(&rec, &meta, &list, None);
        let has_headers: Vec<_> = new.iter().map(|(r, _)| !r.headers.is_empty()).collect();
        assert_eq!(has_headers, [true, false, false, false, true]);
        for (index, (child, meta)) in new.iter().enumerate() {
            assert_eq!((child.connections, child.created_at), (3, 5));
            assert_eq!(child.dir, rec.dir);
            assert_eq!(child.filename, None);
            assert_eq!(meta.selector.as_deref(), Some("b"));
            assert_eq!(meta.list_len, None);
            assert_eq!(JobMeta::read(child.id, child.meta.as_deref()), *meta);
            let member = meta.member.as_ref().unwrap();
            assert_eq!((member.parent, member.root), (rec.id, rec.id));
            assert_eq!((member.siblings, member.count), (5, 5));
            assert_eq!((&member.path, &member.title), (&vec![index], &None));
        }
        let (video, about) = &new[4];
        assert_eq!(video.url, rec.url);
        assert_eq!(about.title.as_deref(), Some("Clip"));
        assert_eq!(about.duration_ms, Some(7));

        // One item is one file, and that can have the user's name.
        let one = children(&rec, &meta, &list, Some(&[1]));
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0.url, "https://cdn.example/2");
        assert_eq!(one[0].0.filename.as_deref(), Some("mine.mp4"));
        let member = one[0].1.member.as_ref().unwrap();
        assert_eq!((member.siblings, member.count), (1, 5));
        assert_eq!(member.path, [1]);
    }
}
