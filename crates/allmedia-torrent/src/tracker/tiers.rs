//! The order trackers are asked in (BEP 12).

use std::collections::HashSet;
use std::fmt;

use super::TrackerName;
use crate::peer_id::random_bytes;

/// The trackers of a torrent, in tiers, in the order they are to be asked.
///
/// Every tracker of a tier is asked before the next tier is looked at, unless
/// [more peers](super::Announcer::announce_more) are needed. Within
/// a tier the order is drawn once, when this is made, so that the clients of
/// a torrent spread over its trackers. A tracker that answers goes to the
/// front of its tier ([`answered`](Self::answered)) and is asked first from
/// then on.
///
/// ```
/// use allmedia_torrent::tracker::Tiers;
///
/// // Always 0 as the random number: each tier comes out rotated by one.
/// let mut tiers = Tiers::new(
///     [vec!["http://a.example/", "http://b.example/"], vec!["udp://backup.example:80"]],
///     |_| 0,
/// );
/// let order: Vec<&str> = tiers.iter().collect();
/// assert_eq!(order, ["http://b.example/", "http://a.example/", "udp://backup.example:80"]);
///
/// tiers.answered("http://a.example/");
/// assert_eq!(tiers.iter().next(), Some("http://a.example/"));
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Tiers {
    /// No tier is empty, and no link is in here twice.
    tiers: Vec<Vec<String>>,
}

impl Tiers {
    /// Takes the tiers as [`Metainfo::tracker_tiers`] gives them and shuffles
    /// each. For a magnet link, whose trackers have no order, make one tier
    /// of them all or one tier of each.
    ///
    /// `random` is asked for a random number below its argument, which is
    /// never 0. Blank links are dropped, and so is a link that was there
    /// before.
    ///
    /// [`Metainfo::tracker_tiers`]: crate::Metainfo::tracker_tiers
    pub fn new<T>(
        tiers: impl IntoIterator<Item = T>,
        mut random: impl FnMut(usize) -> usize,
    ) -> Self
    where
        T: IntoIterator,
        T::Item: AsRef<str>,
    {
        let mut seen = HashSet::new();
        let tiers = tiers
            .into_iter()
            .map(|tier| {
                let mut tier: Vec<String> = tier
                    .into_iter()
                    .map(|link| link.as_ref().trim().to_owned())
                    .filter(|link| !link.is_empty() && seen.insert(link.clone()))
                    .collect();
                // Fisher and Yates: every order is equally likely.
                for last in (1..tier.len()).rev() {
                    tier.swap(last, random(last + 1).min(last));
                }
                tier
            })
            .filter(|tier| !tier.is_empty())
            .collect();
        Self { tiers }
    }

    /// [`Tiers::new`] with the system's random numbers.
    pub fn shuffled<T>(tiers: impl IntoIterator<Item = T>) -> Self
    where
        T: IntoIterator,
        T::Item: AsRef<str>,
    {
        Self::new(tiers, |bound| {
            // Without random numbers the order is a fixed one, which works
            // as well for this client.
            let number = random_bytes().map_or(0, u64::from_ne_bytes);
            (number % bound as u64) as usize
        })
    }

    /// The links in the order to ask them.
    ///
    /// They are complete and can hold secrets; a [`TrackerName`] is for
    /// showing.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.tiers.iter().flatten().map(String::as_str)
    }

    /// The links tier by tier, in the same order.
    pub(super) fn each(&self) -> impl Iterator<Item = &[String]> {
        self.tiers.iter().map(Vec::as_slice)
    }

    /// How many trackers there are.
    pub fn len(&self) -> usize {
        self.tiers.iter().map(Vec::len).sum()
    }

    /// True when there is no tracker.
    pub fn is_empty(&self) -> bool {
        self.tiers.is_empty()
    }

    /// Notes that the tracker behind `link` answered: it moves to the front
    /// of its tier, and the others of the tier keep their order.
    pub fn answered(&mut self, link: &str) {
        for tier in &mut self.tiers {
            if let Some(index) = tier.iter().position(|candidate| candidate == link) {
                tier[..=index].rotate_right(1);
                return;
            }
        }
    }
}

impl fmt::Debug for Tiers {
    /// The trackers by name, without the secrets of their links.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = |tier: &Vec<String>| -> Vec<TrackerName> {
            tier.iter().map(|link| TrackerName::of(link)).collect()
        };
        f.debug_list()
            .entries(self.tiers.iter().map(names))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The highest number allowed: the shuffle leaves everything in place.
    fn in_order(bound: usize) -> usize {
        bound - 1
    }

    fn order(tiers: &Tiers) -> Vec<&str> {
        tiers.iter().collect()
    }

    #[test]
    fn a_tracker_that_answers_moves_to_the_front_of_its_tier() {
        // The second example of BEP 12.
        let mut tiers = Tiers::new([["tracker1", "tracker2", "tracker3"]], in_order);
        assert_eq!(order(&tiers), ["tracker1", "tracker2", "tracker3"]);
        tiers.answered("tracker2");
        assert_eq!(order(&tiers), ["tracker2", "tracker1", "tracker3"]);
        tiers.answered("tracker3");
        assert_eq!(order(&tiers), ["tracker3", "tracker2", "tracker1"]);
        tiers.answered("tracker3");
        tiers.answered("unknown");
        assert_eq!(order(&tiers), ["tracker3", "tracker2", "tracker1"]);
    }

    #[test]
    fn a_backup_never_leaves_its_tier() {
        // The first example of BEP 12.
        let mut tiers = Tiers::new([["tracker1"], ["backup1"], ["backup2"]], in_order);
        tiers.answered("backup2");
        assert_eq!(order(&tiers), ["tracker1", "backup1", "backup2"]);
    }

    #[test]
    fn tiers_are_shuffled_each_on_its_own() {
        // The third example of BEP 12.
        let tiers = Tiers::new([vec!["tracker1", "tracker2"], vec!["backup1"]], |_| 0);
        assert_eq!(order(&tiers), ["tracker2", "tracker1", "backup1"]);
    }

    #[test]
    fn the_shuffle_reaches_every_order() {
        let mut seen = HashSet::new();
        for first in 0..3 {
            for second in 0..2 {
                let mut draws = [first, second].into_iter();
                let tiers = Tiers::new([["a", "b", "c"]], |bound| {
                    let draw = draws.next().unwrap();
                    assert!(draw < bound);
                    draw
                });
                seen.insert(tiers.iter().collect::<String>());
            }
        }
        assert_eq!(seen.len(), 6);
    }

    #[test]
    fn the_system_shuffles_too() {
        let links: Vec<String> = (0..64).map(|number| number.to_string()).collect();
        let tiers = Tiers::shuffled([&links]);
        // The same order twice comes once in 64! runs.
        assert_ne!(order(&tiers), links);
        let mut sorted = order(&tiers);
        sorted.sort_by_key(|link| link.parse::<u32>().ok());
        assert_eq!(sorted, links);
    }

    #[test]
    fn blank_and_repeated_links_are_dropped() {
        let tiers = Tiers::new([vec![" a ", ""], vec!["  "], vec!["b", "a", "b"]], in_order);
        assert_eq!(order(&tiers), ["a", "b"]);
        assert_eq!(tiers.len(), 2);
        assert!(!tiers.is_empty());
        assert!(Tiers::new([[""]], in_order).is_empty());
    }

    #[test]
    fn a_random_number_out_of_range_does_no_harm() {
        let tiers = Tiers::new([["a", "b", "c"]], |_| usize::MAX);
        assert_eq!(order(&tiers), ["a", "b", "c"]);
    }
}
