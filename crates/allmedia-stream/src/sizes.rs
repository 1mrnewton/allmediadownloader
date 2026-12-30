//! How large a stream will be, worked out while its pieces arrive.

/// Of an estimate that nothing measured backs yet, this much is sure enough
/// to turn a download away for. A playlist states the peak of a stream, and
/// that can be twice what it has on the average.
const SURE_WHEN_STATED: f64 = 0.5;

/// The share of the playing time whose size has to be known before the rest
/// can be told from it.
const MEASURED: f64 = 0.1;

/// The estimated size of a stream.
///
/// A playlist says how long each piece plays, and often how many bits per
/// second the stream has. The size of a piece is known from its byte range,
/// or from the moment the server's answer to it begins. So the size of the
/// whole is that of the pieces that are known, and for the others the time
/// they play at the bytes per second that were measured in the known ones.
///
/// What the playlist states is most often the peak, which can be twice the
/// average. So it is no size to show to anybody: before a piece was measured
/// it only tells what the stream will have at the least. After that it counts
/// as much as one more piece, and so soon for little.
///
/// It has no clock and asks nobody. All it knows is what it is told.
#[derive(Debug, Clone)]
pub struct Sizes {
    /// How long each piece plays, in seconds. When no piece says, each counts
    /// for the same.
    seconds: Vec<f64>,
    known: Vec<Option<u64>>,
    /// Bytes per second, as the playlist states them.
    stated: Option<f64>,
    /// How long a piece plays on the average.
    typical: f64,
    /// Pieces of no known size.
    unknown: usize,
    all_bytes: u64,
    /// The sizes that are known of pieces that play.
    timed_bytes: f64,
    timed_seconds: f64,
    unknown_seconds: f64,
}

/// What [`Sizes`] makes of what it was told.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Estimate {
    /// The bytes of the whole stream. `None` until the size of a piece that
    /// plays is known.
    pub total: Option<u64>,
    /// `total` is an estimate: the size of some piece is not known.
    pub estimated: bool,
    /// What the stream will have at the least, as far as can be told. Less
    /// than `total` as long as little is measured.
    pub least: u64,
}

impl Sizes {
    /// The sizes of pieces that play for so many `seconds` each, `None` where
    /// the playlist does not say and zero for one that holds no media.
    /// `bandwidth` is what the playlist states, in bits per second.
    pub fn new(seconds: impl IntoIterator<Item = Option<f64>>, bandwidth: Option<u64>) -> Self {
        let said: Vec<Option<f64>> = seconds
            .into_iter()
            .map(|seconds| seconds.filter(|seconds| seconds.is_finite() && *seconds >= 0.0))
            .collect();
        let playing = || said.iter().flatten().filter(|seconds| **seconds > 0.0);
        let count = playing().count();
        let typical = match count {
            0 => 1.0,
            count => playing().sum::<f64>() / count as f64,
        };
        // Without a time a byte rate says nothing.
        let stated = bandwidth
            .filter(|bits| *bits > 0 && count > 0)
            .map(|bits| bits as f64 / 8.0);
        let seconds: Vec<f64> = (said.iter())
            .map(|seconds| match seconds {
                Some(_) if count == 0 => typical,
                Some(seconds) => *seconds,
                None => typical,
            })
            .collect();
        Self {
            known: vec![None; seconds.len()],
            stated,
            typical,
            unknown: seconds.len(),
            all_bytes: 0,
            timed_bytes: 0.0,
            timed_seconds: 0.0,
            unknown_seconds: seconds.iter().sum(),
            seconds,
        }
    }

    /// The piece at `index` has `bytes`. The last word counts.
    pub fn settle(&mut self, index: usize, bytes: u64) {
        self.forget(index);
        let (Some(known), Some(seconds)) = (self.known.get_mut(index), self.seconds.get(index))
        else {
            return;
        };
        *known = Some(bytes);
        self.unknown -= 1;
        self.unknown_seconds -= seconds;
        self.all_bytes = self.all_bytes.saturating_add(bytes);
        if *seconds > 0.0 {
            self.timed_bytes += bytes as f64;
            self.timed_seconds += seconds;
        }
    }

    /// The piece at `index` does not exist.
    pub fn leave_out(&mut self, index: usize) {
        if index >= self.seconds.len() {
            return;
        }
        self.settle(index, 0);
        self.timed_seconds -= self.seconds[index];
        self.seconds[index] = 0.0;
    }

    fn forget(&mut self, index: usize) {
        let Some(bytes) = self.known.get_mut(index).and_then(Option::take) else {
            return;
        };
        let seconds = self.seconds[index];
        self.unknown += 1;
        self.unknown_seconds += seconds;
        self.all_bytes -= bytes.min(self.all_bytes);
        if seconds > 0.0 {
            self.timed_bytes -= bytes as f64;
            self.timed_seconds -= seconds;
        }
    }

    /// Bytes per second of the pieces that are not known.
    fn rate(&self) -> Option<f64> {
        let measured = self.timed_seconds > 0.0;
        match self.stated {
            Some(stated) => {
                let weight = self.typical;
                Some((self.timed_bytes + stated * weight) / (self.timed_seconds + weight))
            }
            None => measured.then(|| self.timed_bytes / self.timed_seconds),
        }
    }

    /// The size of the whole stream, as far as can be told by now.
    pub fn estimate(&self) -> Estimate {
        if self.unknown == 0 {
            return Estimate {
                total: Some(self.all_bytes),
                estimated: false,
                least: self.all_bytes,
            };
        }
        // Sums of many fractions can end a little beside zero.
        let left = self.unknown_seconds.max(0.0);
        let rest = self.rate().map(|rate| rate * left);
        let all = self.timed_seconds + left;
        let sure = if self.timed_seconds >= all * MEASURED {
            1.0
        } else {
            SURE_WHEN_STATED
        };
        let with = |rest: f64| self.all_bytes.saturating_add(rest as u64);
        Estimate {
            total: rest.filter(|_| self.timed_seconds > 0.0).map(with),
            estimated: true,
            least: with(rest.unwrap_or_default() * sure),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total(sizes: &Sizes) -> Option<u64> {
        sizes.estimate().total
    }

    #[test]
    fn the_rest_plays_at_the_bytes_per_second_of_what_is_known() {
        let mut sizes = Sizes::new([Some(0.0), Some(4.0), Some(4.0), Some(2.0)], None);
        assert_eq!(total(&sizes), None, "nothing to go by");
        // An initialization section says nothing about the media.
        sizes.settle(0, 700);
        assert_eq!(total(&sizes), None);
        sizes.settle(1, 4000);
        assert_eq!(total(&sizes), Some(700 + 4000 + 6000));
        assert!(sizes.estimate().estimated);
        // The last word counts: decrypted, or asked for again.
        sizes.settle(1, 3984);
        sizes.settle(2, 3984);
        sizes.settle(3, 1000);
        let whole = Estimate {
            total: Some(9668),
            estimated: false,
            least: 9668,
        };
        assert_eq!(sizes.estimate(), whole);
    }

    #[test]
    fn what_the_playlist_states_is_no_size_and_soon_counts_for_little() {
        let mut sizes = Sizes::new(vec![Some(4.0); 60], Some(16_000));
        // 240 seconds of 2000 bytes. It is the peak, so not all of it is sure.
        let stated = Estimate {
            total: None,
            estimated: true,
            least: 240_000,
        };
        assert_eq!(sizes.estimate(), stated);
        sizes.settle(0, 4000);
        assert!(total(&sizes).is_some_and(|total| total < 480_000));
        for index in 1..6 {
            sizes.settle(index, 4000);
        }
        let now = sizes.estimate();
        let near = |bytes: u64| (240_000..=276_000).contains(&bytes);
        assert!(now.total.is_some_and(near), "{now:?}");
        assert_eq!(Some(now.least), now.total, "measured");
    }

    #[test]
    fn pieces_without_a_time_count_alike() {
        let mut sizes = Sizes::new([None, None, None, None], Some(8000));
        assert_eq!(total(&sizes), None, "a rate needs a time");
        sizes.settle(0, 100);
        assert_eq!(total(&sizes), Some(400));

        // All are said to play no time at all.
        let mut sizes = Sizes::new([Some(0.0), Some(0.0), Some(f64::NAN)], None);
        sizes.settle(1, 50);
        assert_eq!(total(&sizes), Some(150));
    }

    #[test]
    fn a_piece_that_does_not_exist_is_no_part_of_it() {
        let mut sizes = Sizes::new(vec![Some(4.0); 4], None);
        sizes.settle(0, 100);
        sizes.leave_out(3);
        assert_eq!(total(&sizes), Some(300));
        sizes.settle(1, 100);
        sizes.settle(2, 100);
        assert!(!sizes.estimate().estimated);
        assert_eq!(total(&sizes), Some(300));
        // A place that is not there changes nothing.
        sizes.settle(9, 5);
        sizes.leave_out(9);
        assert_eq!(total(&sizes), Some(300));
    }
}
