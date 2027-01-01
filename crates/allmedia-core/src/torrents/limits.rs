//! What one torrent may take and give, beside the limits that count for all.
//!
//! The two kinds of speed limit count together, so the smaller one is what is
//! seen. When it stops sending is another matter: there the torrent's own
//! word takes the place of the general one, whichever is higher.

use std::sync::{Arc, Mutex, PoisonError, Weak};

use allmedia_engine::{RateLimiter, RateShare};
use allmedia_settings::{Change, Field, Invalid, SPEED, Settings, Values, slower};
use allmedia_torrent::session::{Taken, Throttle};

use super::record::{SeedLimit, TorrentMeta};

/// The limits of one torrent alone
/// ([`crate::CoreHandle::set_torrent_limits`]). `None` is as in the settings,
/// now and when these change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TorrentLimits {
    /// Bytes per second that it may download, from its peers and from web
    /// servers together. The limit of the settings counts as well, so the
    /// smaller of the two holds. It can be what [`Values::limit_download`]
    /// can be: from 1 KB/s to 999,999 KB/s, with 1024 bytes in a KB.
    pub download: Option<u64>,
    /// Bytes per second that it may send, in the same way: beside
    /// [`Values::limit_upload`].
    pub upload: Option<u64>,
    /// When it stops sending. This takes the place of
    /// [`Values::seed_ratio`] and [`Values::seed_time`], and may be more or
    /// less than they say. With both off it goes on until it is stopped.
    pub seeding: Option<SeedLimit>,
}

/// The limits that a torrent keeps to: its own and the general ones together
/// ([`crate::TorrentDetails::in_force`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LimitsInForce {
    /// Bytes per second that it may download at most. `None`: as many as
    /// come. The general limit is that of this hour, by the user's schedule.
    pub download: Option<u64>,
    /// Bytes per second that it may send at most.
    pub upload: Option<u64>,
    /// When it stops sending.
    pub seeding: SeedLimit,
}

impl TorrentLimits {
    pub(crate) fn of(torrent: &TorrentMeta) -> Self {
        Self {
            download: torrent.download_limit,
            upload: torrent.upload_limit,
            seeding: torrent.seed_limit,
        }
    }

    /// Whether each of them can be. The ranges are those of the settings.
    pub(crate) fn check(&self) -> Result<(), Invalid> {
        check_speed(Field::LimitDownload, self.download)?;
        check_speed(Field::LimitUpload, self.upload)?;
        self.seeding.map_or(Ok(()), SeedLimit::check)
    }

    /// With the general limits, of which a speed of 0 is none.
    pub(crate) fn with(&self, (down, up): (u64, u64), settings: &Values) -> LimitsInForce {
        let general = |rate: u64| (rate > 0).then_some(rate);
        LimitsInForce {
            download: slower(self.download, general(down)),
            upload: slower(self.upload, general(up)),
            seeding: self.seeding.unwrap_or(SeedLimit::of(settings)),
        }
    }
}

fn check_speed(field: Field, speed: Option<u64>) -> Result<(), Invalid> {
    let bytes = |kbs: &u32| u64::from(*kbs) * 1024;
    let (least, most) = (bytes(SPEED.start()), bytes(SPEED.end()));
    match speed {
        Some(speed) if !(least..=most).contains(&speed) => Err(Invalid {
            field,
            value: speed.to_string(),
            why: format!("it goes from {least} to {most} bytes per second"),
        }),
        _ => Ok(()),
    }
}

impl SeedLimit {
    /// Whether it could be in the settings.
    pub(crate) fn check(self) -> Result<(), Invalid> {
        let mut rules = Settings::default();
        rules.apply(Change::SeedRatio(self.ratio))?;
        rules.apply(Change::SeedTime(self.time))?;
        Ok(())
    }
}

/// The speed limits of one torrent alone. A clone is the same two, so they can
/// be changed while the session has one.
#[derive(Debug, Clone, Default)]
pub(crate) struct OwnLimits {
    down: Arc<Own>,
    up: Arc<Own>,
}

impl OwnLimits {
    pub(crate) fn set(&self, limits: &TorrentLimits) {
        self.down.set(limits.download);
        self.up.set(limits.upload);
    }

    /// What the session asks before it downloads. `all` is the torrent's share
    /// of the limit for everybody.
    pub(crate) fn down(&self, all: RateShare) -> Arc<dyn Throttle> {
        self.down.beside(all)
    }

    /// The same for what it sends.
    pub(crate) fn up(&self, all: RateShare) -> Arc<dyn Throttle> {
        self.up.beside(all)
    }
}

/// One of the two.
#[derive(Debug, Default)]
struct Own {
    limiter: RateLimiter,
    /// What the session has of it, in this run. The share in there is to know
    /// of every change.
    both: Mutex<Weak<Both>>,
}

impl Own {
    fn set(&self, speed: Option<u64>) {
        let speed = speed.unwrap_or(0);
        // Held to the end, so that no share is made between the two steps and
        // hears of neither.
        let both = self.both.lock().unwrap_or_else(PoisonError::into_inner);
        self.limiter.set_rate(speed);
        if let Some(both) = both.upgrade() {
            both.all.set_cap(speed);
        }
    }

    fn beside(&self, all: RateShare) -> Arc<dyn Throttle> {
        let mut both = self.both.lock().unwrap_or_else(PoisonError::into_inner);
        all.set_cap(self.limiter.rate());
        let own = self.limiter.clone();
        let throttle = Arc::new(Both { own, all });
        *both = Arc::downgrade(&throttle);
        throttle
    }
}

/// A torrent's own limit, and its share of the one for everybody.
///
/// Every byte counts for both at once, and the longer wait is what is seen.
/// The share knows the own limit as its cap, so whatever this torrent may not
/// use of the limit for everybody goes to the others.
#[derive(Debug)]
struct Both {
    own: RateLimiter,
    all: RateShare,
}

impl Throttle for Both {
    fn take(&self, bytes: u64) -> Taken<'_> {
        Box::pin(async move {
            tokio::join!(self.own.consume(bytes), self.all.consume(bytes));
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::Duration,
    };

    use allmedia_settings::{RatioLimit, TimeLimit};
    use tokio::{task::JoinSet, time::sleep};

    use super::*;

    const KIB: u64 = 1024;

    /// What the session asks for at a time.
    const STEP: u64 = 16 * KIB;

    /// Connections of a torrent that take as much as they get, until this is
    /// dropped.
    #[derive(Default)]
    struct Taker {
        taken: Arc<AtomicU64>,
        connections: JoinSet<()>,
    }

    impl Taker {
        fn new(throttle: &Arc<dyn Throttle>, connections: usize) -> Self {
            let mut taker = Self::default();
            for _ in 0..connections {
                let (throttle, taken) = (throttle.clone(), taker.taken.clone());
                taker.connections.spawn(async move {
                    loop {
                        throttle.take(STEP).await;
                        taken.fetch_add(STEP, Ordering::Relaxed);
                        // A network that gives 4 MiB/s for each of them.
                        sleep(Duration::from_millis(4)).await;
                    }
                });
            }
            taker
        }

        fn taken(&self) -> u64 {
            self.taken.load(Ordering::Relaxed)
        }
    }

    /// The bytes per second of each, over so many seconds. The clock is that of
    /// the test: it stands while somebody has something to do, and then goes to
    /// the next moment that somebody waits for.
    async fn speeds<const N: usize>(seconds: u64, takers: [&Taker; N]) -> [u64; N] {
        // The parts settle.
        sleep(Duration::from_secs(10)).await;
        let before = takers.map(Taker::taken);
        sleep(Duration::from_secs(seconds)).await;
        let mut speeds = takers.map(Taker::taken);
        for (speed, before) in speeds.iter_mut().zip(before) {
            *speed = (*speed - before) / seconds;
        }
        speeds
    }

    #[track_caller]
    fn assert_about(speed: u64, wanted: u64) {
        let range = wanted * 95 / 100..=wanted * 105 / 100;
        assert!(range.contains(&speed), "{speed}, not {wanted}");
    }

    /// A torrent with a limit of its own, for downloads if `is_down`.
    fn limited(all: &RateLimiter, speed: Option<u64>, is_down: bool) -> Arc<dyn Throttle> {
        let own = OwnLimits::default();
        match is_down {
            true => {
                own.set(&TorrentLimits {
                    download: speed,
                    ..TorrentLimits::default()
                });
                own.down(all.share())
            }
            false => {
                own.set(&TorrentLimits {
                    upload: speed,
                    ..TorrentLimits::default()
                });
                own.up(all.share())
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_own_limit_holds_while_another_torrent_has_none() {
        for is_down in [true, false] {
            let all = RateLimiter::unlimited();
            let one = Taker::new(&limited(&all, Some(300 * KIB), is_down), 5);
            let other = Taker::new(&limited(&all, None, is_down), 5);
            let [one, other] = speeds(60, [&one, &other]).await;
            assert_about(one, 300 * KIB);
            // All that its network gives.
            assert!(other > 10_000 * KIB, "{other}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_smaller_of_the_two_holds() {
        // At the slowest speeds one step of the session takes 16 seconds.
        for (general, own, connections, seconds) in [
            (100, 400, 5, 60),
            (400, 100, 5, 60),
            (300, 310, 1, 60),
            (2, 1, 1, 800),
            (1, 2, 1, 800),
        ] {
            let all = RateLimiter::new(general * KIB);
            let throttle = limited(&all, Some(own * KIB), true);
            let taker = Taker::new(&throttle, connections);
            let [speed] = speeds(seconds, [&taker]).await;
            assert_about(speed, general.min(own) * KIB);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_one_may_not_use_is_for_the_other() {
        // Near an even part too, where room to grow would take most from the
        // other, and beyond it, where the own limit makes no difference.
        for (general, own, is_down, seconds) in [
            (1000, 100, true, 40),
            (1000, 300, true, 40),
            (1000, 350, false, 40),
            (1000, 400, true, 40),
            (1000, 400, false, 40),
            (1000, 480, true, 40),
            (1000, 800, true, 40),
            (10_240, 4096, true, 10),
            (100, 1, true, 200),
        ] {
            let all = RateLimiter::new(general * KIB);
            let one = Taker::new(&limited(&all, Some(own * KIB), is_down), 5);
            let other = Taker::new(&limited(&all, None, is_down), 5);
            let [one, other] = speeds(seconds, [&one, &other]).await;
            let part = own.min(general / 2) * KIB;
            // The last step of each connection.
            let last = STEP * 5 / seconds;
            assert!(one <= part + last, "{own}: {one}");
            let rest = general * KIB - part;
            assert!(other >= rest * 98 / 100, "{own}: {other}, not {rest}");
            assert!(
                one + other <= general * KIB + 2 * last,
                "{own}: {one} {other}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn many_with_low_limits_leave_the_rest_too() {
        let all = RateLimiter::new(1000 * KIB);
        let limit = Some(10 * KIB);
        let low = [(); 8].map(|()| Taker::new(&limited(&all, limit, true), 5));
        let other = Taker::new(&limited(&all, None, true), 5);
        let [other, one, ..] = speeds(40, [&other, &low[0], &low[7]]).await;
        assert!(other >= 920 * KIB * 98 / 100, "{other}");
        assert!(one <= 10 * KIB + STEP * 5 / 40, "{one}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_rest_is_what_the_limit_of_now_leaves() {
        let own = OwnLimits::default();
        let download = |speed: Option<u64>| TorrentLimits {
            download: speed,
            ..TorrentLimits::default()
        };
        let all = RateLimiter::new(1000 * KIB);
        // The session has it already when the limit comes.
        let one = Taker::new(&own.down(all.share()), 5);
        let other = Taker::new(&limited(&all, None, true), 5);
        for (speed, rest) in [(400, 600), (300, 700), (1, 999)] {
            own.set(&download(Some(speed * KIB)));
            let [_, other] = speeds(40, [&one, &other]).await;
            assert!(other >= rest * KIB * 98 / 100, "{speed}: {other}");
        }
        // Who waits for the slow one hears at once that it is over.
        own.set(&download(None));
        for speed in speeds(40, [&one, &other]).await {
            assert_about(speed, 500 * KIB);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_next_run_of_a_torrent_knows_its_limit_too() {
        let own = OwnLimits::default();
        let limit = |speed: u64| TorrentLimits {
            download: Some(speed * KIB),
            ..TorrentLimits::default()
        };
        own.set(&limit(400));
        let all = RateLimiter::new(1000 * KIB);
        drop(own.down(all.share()));
        let _one = Taker::new(&own.down(all.share()), 5);
        let other = Taker::new(&limited(&all, None, true), 5);
        for (speed, rest) in [(400, 600), (300, 700)] {
            own.set(&limit(speed));
            let [other] = speeds(40, [&other]).await;
            assert!(other >= rest * KIB * 98 / 100, "{speed}: {other}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_counts_for_those_who_wait_already() {
        let own = OwnLimits::default();
        let download = |speed: Option<u64>| TorrentLimits {
            download: speed,
            ..TorrentLimits::default()
        };
        own.set(&download(Some(KIB)));
        let all = RateLimiter::unlimited();
        let taker = Taker::new(&own.down(all.share()), 5);
        let [slow] = speeds(60, [&taker]).await;
        assert!(slow < 3 * KIB, "{slow}");
        own.set(&download(None));
        let [fast] = speeds(60, [&taker]).await;
        assert!(fast > 10_000 * KIB, "{fast}");
    }

    #[test]
    fn the_ranges_are_those_of_the_settings() {
        let speeds = |speed: u64| {
            let down = TorrentLimits {
                download: Some(speed),
                ..TorrentLimits::default()
            };
            let up = TorrentLimits {
                upload: Some(speed),
                ..TorrentLimits::default()
            };
            [down.check(), up.check()]
        };
        for speed in [1024, 1025, 999_999 * 1024] {
            assert_eq!(speeds(speed), [Ok(()), Ok(())]);
        }
        for speed in [0, 1023, 999_999 * 1024 + 1] {
            let fields = speeds(speed).map(|wrong| wrong.unwrap_err().field);
            assert_eq!(fields, [Field::LimitDownload, Field::LimitUpload]);
        }
        let wrong = speeds(5)[0].clone().unwrap_err();
        let words = "`limit_download` can't be 5: it goes from 1024 to 1023998976 bytes per second";
        assert_eq!(wrong.to_string(), words);

        let seeding = |tenths: u32, minutes: u32| {
            let seeding = SeedLimit {
                ratio: RatioLimit { on: true, tenths },
                time: TimeLimit { on: false, minutes },
            };
            let limits = TorrentLimits {
                seeding: Some(seeding),
                ..TorrentLimits::default()
            };
            limits.check().map_err(|wrong| wrong.field)
        };
        assert_eq!(seeding(1, 1), Ok(()));
        assert_eq!(seeding(1000, 525_600), Ok(()));
        assert_eq!(seeding(0, 1), Err(Field::SeedRatio));
        assert_eq!(seeding(1001, 1), Err(Field::SeedRatio));
        assert_eq!(seeding(1, 0), Err(Field::SeedTime));
        assert_eq!(seeding(1, 525_601), Err(Field::SeedTime));
    }

    #[test]
    fn what_is_in_force_is_told() {
        let mut settings = Values::default();
        settings.seed_ratio.tenths = 7;
        let none = TorrentLimits::default().with((0, 0), &settings);
        let general = SeedLimit::of(&settings);
        let expected = LimitsInForce {
            seeding: general,
            ..LimitsInForce::default()
        };
        assert_eq!(none, expected);
        let mut own = general;
        own.ratio.tenths = 30;
        let limits = TorrentLimits {
            download: Some(5000),
            upload: Some(5000),
            seeding: Some(own),
        };
        let both = limits.with((4000, 6000), &settings);
        assert_eq!((both.download, both.upload), (Some(4000), Some(5000)));
        assert_eq!(both.seeding, own);
    }
}
