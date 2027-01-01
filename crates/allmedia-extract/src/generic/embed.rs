//! A page whose only video that can be had is shown by another page. What is
//! left out of the first one is told with what the second one has.

use std::collections::HashSet;

use allmedia_types::{LeftOut, LeftOutReason, PlaylistEntry};
use url::Url;

use super::{ID, ids};
use crate::Extraction;

/// A player on another page, and the videos that are left out of the page
/// that shows it. See [`Extraction::Embed`].
#[derive(Debug, Clone, PartialEq)]
pub struct Embed {
    url: Url,
    /// Those in front of the player, in the order of the page.
    before: Vec<Missing>,
    after: Vec<Missing>,
}

/// A video that is left out.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Missing {
    pub(super) item: LeftOut,
    /// The file it is known by. Its id is good for its own page only.
    pub(super) file: Option<Url>,
}

impl Missing {
    /// The id that the video would have on the page at `page`.
    fn id_on(&self, page: &Url) -> Option<String> {
        ids::of_files(page, &[Some(self.file.as_ref()?)]).pop()
    }
}

impl Embed {
    /// `place` of the videos that are `missing` stand in front of the player.
    pub(super) fn new(url: Url, mut missing: Vec<Missing>, place: usize) -> Self {
        let after = missing.split_off(place.min(missing.len()));
        Self {
            url,
            before: missing,
            after,
        }
    }

    /// The page with the player.
    pub fn url(&self) -> &Url {
        &self.url
    }

    fn missing(&self) -> impl Iterator<Item = &Missing> {
        self.before.iter().chain(&self.after)
    }

    /// Whether one of the videos that are left out is under DRM.
    pub(crate) fn has_protected(&self) -> bool {
        self.missing()
            .any(|one| one.item.reason == LeftOutReason::Protected)
    }

    /// Takes out the videos that have one of the ids in `known` on `page`.
    fn forget(&mut self, page: &Url, known: &HashSet<String>) {
        for missing in [&mut self.before, &mut self.after] {
            missing.retain(|one| one.id_on(page).is_none_or(|id| !known.contains(&id)));
        }
    }

    /// This player with what is left out of the page `outer` as well, which
    /// led to the page that has this one.
    pub(crate) fn inside(mut self, mut outer: Self) -> Self {
        let known = self.missing().filter_map(|one| one.id_on(&outer.url));
        let known = known.collect();
        let page = outer.url.clone();
        outer.forget(&page, &known);
        outer.before.append(&mut self.before);
        self.after.append(&mut outer.after);
        Self {
            before: outer.before,
            ..self
        }
    }

    /// Adds what is left out to `found`, which is what the page with the
    /// player has: that stands in the place of the player, so all behind it
    /// moves on. A video that both pages have is told once, as the second one
    /// tells it.
    ///
    /// A file that a site shares can't say what became of others.
    pub(crate) fn tell(mut self, found: &mut Extraction) {
        let (extractor, page, had, left_out) = match found {
            Extraction::Media(info) => {
                let had = vec![info.id.clone()];
                (&info.extractor, &info.webpage_url, had, &mut info.left_out)
            }
            Extraction::Playlist(list) => {
                let id = |entry: &PlaylistEntry| match entry {
                    PlaylistEntry::Media(info) => info.id.clone(),
                    PlaylistEntry::Url { .. } => String::new(),
                };
                let had = list.entries.iter().map(id).collect();
                (&list.extractor, &list.webpage_url, had, &mut list.left_out)
            }
            Extraction::File(_) | Extraction::Redirect(_) | Extraction::Embed(_) => return,
        };
        let inside = had.len() + left_out.len();
        // The ids that a site gives are of another kind.
        if extractor == ID {
            let known = had.into_iter().chain(left_out.iter().map(|o| o.id.clone()));
            self.forget(page, &known.collect());
        }
        let place = self.before.len();
        let at = |(index, one): (usize, Missing)| {
            let mut item = one.item;
            item.index = index;
            item
        };
        left_out.iter_mut().for_each(|item| item.index += place);
        left_out.splice(0..0, (0..).zip(self.before).map(at));
        left_out.extend((place + inside..).zip(self.after).map(at));
    }
}
