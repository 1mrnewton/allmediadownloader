//! `SpeedMeter` over time, fed with made-up instants: nothing here sleeps.

#![allow(clippy::unwrap_used)]

use std::{
    ops::RangeInclusive,
    time::{Duration, Instant},
};

use allmedia_engine::{Progress, SpeedMeter};

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const RATE: u64 = 2 * MIB;

/// What the meter said at one reading.
#[derive(Debug, Clone, Copy)]
struct Reading {
    ms: u64,
    downloaded: u64,
    speed: u64,
    eta: Option<u64>,
}

/// Feeds the meter at the given times. `counter` gives the bytes so far.
fn feed(
    times: impl IntoIterator<Item = u64>,
    total: u64,
    counter: impl Fn(u64) -> u64,
) -> Vec<Reading> {
    let mut meter = SpeedMeter::new();
    let t0 = Instant::now();
    times
        .into_iter()
        .map(|ms| {
            let downloaded = counter(ms);
            let speed = meter.sample(t0 + Duration::from_millis(ms), downloaded);
            let eta = meter.eta_secs(&Progress {
                downloaded,
                total: Some(total),
                connections: 4,
            });
            Reading {
                ms,
                downloaded,
                speed,
                eta,
            }
        })
        .collect()
}

fn every(step: u64, until: u64) -> impl Iterator<Item = u64> {
    (0..=until).step_by(step as usize)
}

/// `RATE` delivered as one burst every 500 ms, the first one at `phase`.
fn bursts(phase: u64) -> impl Fn(u64) -> u64 {
    move |ms| {
        if ms < phase {
            0
        } else {
            ((ms - phase) / 500 + 1) * (RATE / 2)
        }
    }
}

fn off_by(value: u64, wanted: u64) -> f64 {
    (value as f64 - wanted as f64).abs() / wanted as f64
}

#[test]
fn smooth_rate_is_exact_from_the_second_rise() {
    // The first rise alone counts over a full second, so that a burst right
    // after the start is not a spike.
    let readings = feed(every(100, 20_000), 100 * RATE, |ms| ms * RATE / 1000);
    assert!(off_by(readings[1].speed, RATE / 10) < 0.001);
    for r in &readings[2..] {
        assert!(off_by(r.speed, RATE) < 0.001, "{r:?}");
    }
}

#[test]
fn bursts_every_500_ms_never_spike_and_read_within_1_percent_after_1_s() {
    for phase in [100, 200, 300, 400, 500] {
        for r in feed(every(100, 60_000), 100 * RATE, bursts(phase)) {
            assert!(r.speed <= RATE + 1, "phase {phase}: {r:?}");
            if r.ms >= 1000 {
                assert!(off_by(r.speed, RATE) < 0.01, "phase {phase}: {r:?}");
            }
        }
    }
}

#[test]
fn sampling_every_100_ms_and_every_1_s_agree_within_5_percent_from_1_s_on() {
    let total = 100 * RATE;
    for phase in [100, 200, 300, 400, 500] {
        let fast = feed(every(100, 60_000), total, bursts(phase));
        let slow = feed(every(1000, 60_000), total, bursts(phase));
        for s in &slow[1..] {
            let f = fast[(s.ms / 100) as usize];
            assert_eq!(f.ms, s.ms);
            assert!(
                off_by(s.speed, f.speed) < 0.05,
                "phase {phase}: {f:?} {s:?}"
            );
        }
    }
}

#[test]
fn irregular_sampling_up_to_1_4_s_apart_agrees_within_20_percent_after_5_s() {
    // Steps between 40 ms and 1.4 s. A burst counts from when it was seen, and
    // after a long step that is over a second late in a window of 5 s.
    let steps = [40, 260, 700, 1000, 1400, 600];
    let mut now = 0;
    let times: Vec<u64> = std::iter::once(0)
        .chain(steps.iter().cycle().take(90).map(|step| {
            now += step;
            now
        }))
        .collect();
    for phase in [100, 300, 500] {
        let readings = feed(times.clone(), 100 * RATE, bursts(phase));
        for r in readings.iter().filter(|r| r.ms >= 5000) {
            assert!(off_by(r.speed, RATE) < 0.20, "phase {phase}: {r:?}");
        }
    }
}

#[test]
fn time_left_on_bursts_moves_under_10_percent_and_is_within_15_percent_of_the_truth() {
    let total = 100 * RATE;
    for phase in [100, 200, 300, 400, 500] {
        let readings = feed(every(100, 85_000), total, bursts(phase));
        // Withheld for the first moments, then always there.
        assert!(readings.iter().all(|r| r.ms < 2000 || r.eta.is_some()));
        for r in &readings {
            let Some(eta) = r.eta else { continue };
            let truth = (100_000 + phase - 500 - r.ms) as f64 / 1000.0;
            assert!((eta as f64 - truth).abs() / truth < 0.15, "{r:?}");
        }
        for pair in readings.windows(2) {
            if let (Some(a), Some(b)) = (pair[0].eta, pair[1].eta) {
                assert!(off_by(b, a) < 0.10, "phase {phase}: {pair:?}");
            }
        }
    }
}

#[test]
fn time_left_is_never_more_than_2_s_off_in_the_last_15_s() {
    let total = 100 * RATE;
    for phase in [100, 300, 500] {
        let end = 99_500 + phase;
        for r in feed(every(100, end), total, bursts(phase)) {
            if r.ms >= 85_000 {
                let truth = (end - r.ms) as f64 / 1000.0;
                let off = r.eta.unwrap() as f64 - truth;
                assert!(off.abs() <= 2.0, "phase {phase}: {r:?}, wanted {truth}");
            }
        }
    }
}

#[test]
fn time_left_on_bursts_every_500_ms_only_counts_down() {
    let total = 100 * RATE;
    for phase in [100, 300, 500] {
        let readings = feed(every(100, 99_000), total, bursts(phase));
        for pair in readings.windows(2).filter(|p| p[0].eta.is_some()) {
            assert!(pair[1].eta <= pair[0].eta, "phase {phase}: {pair:?}");
        }
    }
}

#[test]
fn stall_at_2_mib_s_halves_in_3_s_reads_0_within_5_s_and_never_rises() {
    let last = 20_000;
    let arrive = bursts(500);
    let readings = feed(every(100, 40_000), 100 * RATE, |ms| arrive(ms.min(last)));
    let stalled: Vec<_> = readings.iter().filter(|r| r.ms >= last).collect();
    for pair in stalled.windows(2) {
        assert!(pair[1].speed <= pair[0].speed, "{pair:?}");
    }
    for r in stalled {
        if r.ms >= last + 3000 {
            assert!(r.speed <= RATE / 2, "{r:?}");
        }
        if r.ms >= last + 5000 {
            assert_eq!((r.speed, r.eta), (0, None), "{r:?}");
        }
    }
}

#[test]
fn after_a_60_s_stall_speed_climbs_at_once_and_is_back_in_1_2_s_and_time_left_in_2_s() {
    let counter = |ms: u64| (ms.min(20_000) + ms.saturating_sub(80_000)) * RATE / 1000;
    for r in feed(every(100, 100_000), 200 * RATE, counter) {
        assert!(r.speed <= RATE + RATE / 1000, "{r:?}");
        if r.ms >= 80_600 {
            assert!(r.speed > RATE / 4, "{r:?}");
        }
        if r.ms >= 81_200 {
            assert!(off_by(r.speed, RATE) < 0.01, "{r:?}");
        }
        if r.ms > 80_000 {
            let truth = (200 * RATE - r.downloaded) / RATE;
            match r.eta {
                Some(eta) => assert!(off_by(eta, truth) < 0.02, "{r:?}"),
                None => assert!(r.ms < 82_000, "{r:?}"),
            }
        }
    }
}

#[test]
fn after_an_8_s_stall_the_time_left_is_within_5_percent_as_soon_as_it_shows() {
    let counter = |ms: u64| (ms.min(20_000) + ms.saturating_sub(28_000)) * RATE / 1000;
    for r in feed(every(100, 60_000), 200 * RATE, counter) {
        if r.ms > 28_000 {
            let truth = (200 * RATE - r.downloaded) / RATE;
            match r.eta {
                Some(eta) => assert!(off_by(eta, truth) < 0.05, "{r:?}, wanted {truth}"),
                None => assert!(r.ms <= 29_100, "{r:?}"),
            }
        }
    }
}

#[test]
fn a_4_s_hiccup_adds_at_most_half_to_the_time_left_and_is_gone_in_30_s() {
    let counter = |ms: u64| (ms.min(20_000) + ms.saturating_sub(24_000)) * RATE / 1000;
    for r in feed(every(100, 60_000), 200 * RATE, counter) {
        let truth = (200 * RATE - r.downloaded) / RATE;
        if r.ms > 2000 {
            assert!(
                off_by(r.eta.unwrap(), truth) < 0.50,
                "{r:?}, wanted {truth}"
            );
        }
        if r.ms >= 54_000 {
            assert!(
                off_by(r.eta.unwrap(), truth) < 0.02,
                "{r:?}, wanted {truth}"
            );
        }
    }
}

#[test]
fn restart_from_a_lower_count_resets_to_0_then_reads_the_new_rate() {
    // A resumed download: the counter does not start at 0.
    let counter = |ms: u64| {
        if ms < 10_000 {
            500 * MIB + ms * RATE / 1000
        } else {
            (ms - 10_000) * (RATE / 4) / 1000
        }
    };
    for r in feed(every(100, 20_000), 1000 * MIB, counter) {
        match r.ms {
            0 | 10_000 => assert_eq!((r.speed, r.eta), (0, None), "{r:?}"),
            100 | 10_100 => assert!(r.speed <= RATE / 10 && r.eta.is_none(), "{r:?}"),
            ms if ms < 10_000 => assert!(off_by(r.speed, RATE) < 0.001, "{r:?}"),
            _ => assert!(off_by(r.speed, RATE / 4) < 0.001, "{r:?}"),
        }
    }
}

#[test]
fn doubled_rate_is_half_followed_in_3_s_and_fully_in_5_5_s() {
    let turn = 20_000;
    let arrive = bursts(500);
    let counter = |ms: u64| arrive(ms) + arrive(ms.max(turn)) - arrive(turn);
    for r in feed(every(100, 40_000), 200 * RATE, counter) {
        assert!(r.speed <= 2 * RATE + 1, "overshoot: {r:?}");
        if r.ms >= turn + 3000 {
            assert!(r.speed >= RATE * 3 / 2, "{r:?}");
        }
        if r.ms >= turn + 5500 {
            assert!(off_by(r.speed, 2 * RATE) < 0.01, "{r:?}");
        }
    }
}

#[test]
fn limited_clumps_keep_speed_within_5_and_time_left_within_15_percent_after_five_rounds() {
    // 200 KB/s: eight connections write one after another within 400 ms, then
    // all wait off the debt until the next round. A round of 16 KiB each is what
    // the engine's limit lets through, one of 32 KiB twice as uneven.
    for (write, period) in [(16 * KIB, 650), (32 * KIB, 1300)] {
        let round = 8 * write;
        let rate = round * 1000 / period;
        let counter = |ms: u64| ms / period * round + (ms % period / 50).min(8) * write;
        let total = 300 * round;
        let readings = feed(every(100, 120_000), total, counter);
        for pair in readings.windows(2).filter(|p| p[0].ms >= 5 * period) {
            let r = pair[1];
            assert!(off_by(r.speed, rate) < 0.05, "{r:?}, wanted {rate}");
            let (a, b) = (pair[0].eta.unwrap(), r.eta.unwrap());
            let truth = (total - r.downloaded) / rate;
            assert!(off_by(b, truth) < 0.15, "{pair:?}, wanted {truth}");
            assert!(off_by(b, a) < 0.10, "{pair:?}");
        }
    }
}

#[test]
fn writes_that_come_sooner_than_before_never_read_as_a_stall() {
    // A server that is slow to get going: two writes 5 s apart, then one every
    // 1.5 s.
    let write = 256 * KIB;
    let counter = |ms: u64| match ms {
        0..5000 => 0,
        5000..10_000 => write,
        _ => (2 + (ms - 10_000) / 1500) * write,
    };
    let rate = write * 1000 / 1500;
    for r in feed(every(100, 60_000), 1000 * write, counter) {
        if r.ms >= 5000 {
            assert!(r.speed >= rate / 5, "{r:?}");
        }
        if r.ms >= 20_000 {
            assert!(r.speed >= rate / 2, "{r:?}, wanted {rate}");
        }
        if r.ms >= 40_000 {
            assert!(off_by(r.speed, rate) < 0.10, "{r:?}, wanted {rate}");
        }
    }
}

/// The most a connection holds back: the engine's default write buffer.
const WRITE: u64 = 256 * KIB;

fn from(readings: &[Reading], ms: u64) -> &[Reading] {
    &readings[readings.partition_point(|r| r.ms < ms)..]
}

#[test]
fn sampled_every_1_7_s_bursts_every_500_ms_read_within_15_percent_after_10_s() {
    let readings = feed(every(1700, 300_000), 900 * RATE, bursts(500));
    for r in from(&readings, 10_000) {
        assert!(off_by(r.speed, RATE) < 0.15, "{r:?}");
    }
}

#[test]
fn smooth_rate_with_uneven_first_readings_never_reads_too_high() {
    for r in feed([0, 300, 450, 600, 700], 100 * RATE, |ms| ms * RATE / 1000) {
        assert!(r.speed <= RATE + 1, "{r:?}");
        assert!(r.ms <= 300 || off_by(r.speed, RATE) < 0.001, "{r:?}");
    }
}

#[test]
fn a_resumed_count_that_comes_one_reading_late_is_out_of_the_speed_at_the_next() {
    let counter = |ms: u64| match ms {
        0 => 0,
        _ => 500 * MIB + (ms - 100) * RATE / 1000,
    };
    let readings = feed(every(100, 60_000), 1000 * MIB, counter);
    for r in from(&readings, 200) {
        assert!(off_by(r.speed, RATE) < 0.001, "{r:?}");
        let truth = (1000 * MIB - r.downloaded) / RATE;
        assert!(r.eta.is_none_or(|eta| off_by(eta, truth) < 0.02), "{r:?}");
    }
}

/// A transfer as the engine runs one, on a link that delivers a set number of
/// bytes per second.
///
/// What a connection receives is passed on in pieces of [`PIECE`] bytes. It adds
/// them to the counter once it holds [`WRITE`] bytes, or with the first piece
/// 250 ms after it last did. A timer that ticks every 250 ms does the same for
/// pieces that would have to wait for the next. At the end of its range a
/// connection writes what it has and takes half of the largest range left, or
/// leaves for good if that is under 2 MiB.
mod simulated {
    use super::{KIB, MIB, WRITE};

    const PIECE: f64 = (16 * KIB) as f64;
    const FLUSH_EVERY: f64 = 0.25;
    /// The time between two looks at the connections, in seconds.
    const STEP: f64 = 0.005;

    /// SplitMix64: a few lines, and the same numbers everywhere.
    pub(crate) struct Random(pub(crate) u64);

    impl Random {
        /// Evenly between `low` and `high`.
        pub(crate) fn between(&mut self, low: f64, high: f64) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            low + (high - low) * ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }

        /// Between `low` and `high`, each doubling as likely as the next.
        pub(crate) fn scale(&mut self, low: f64, high: f64) -> f64 {
            low * (high / low).powf(self.between(0.0, 1.0))
        }
    }

    struct Connection {
        /// Its share of the link, against that of the others.
        weight: f64,
        /// Bytes received but not written.
        buffer: f64,
        /// Bytes of its range not received yet.
        left: f64,
        /// When its request is answered, in seconds.
        opens: f64,
        /// When it last wrote.
        flushed: f64,
        /// When its timer ticks next.
        tick: f64,
        gone: bool,
    }

    pub(crate) struct Transfer {
        /// Bytes per second, all connections together.
        pub(crate) rate: f64,
        connections: Vec<Connection>,
        random: Random,
        now: f64,
        written: f64,
    }

    impl Transfer {
        /// `total` bytes over up to `count` connections, whose rates differ by
        /// up to 30%.
        pub(crate) fn new(rate: f64, count: usize, total: f64, mut random: Random) -> Self {
            let count = count.min((total / MIB as f64) as usize).max(1);
            let connections = (0..count)
                .map(|_| {
                    let opens = random.between(0.0, 0.3);
                    Connection {
                        weight: random.between(1.0, 1.3),
                        buffer: 0.0,
                        left: total / count as f64,
                        opens,
                        flushed: opens,
                        tick: opens + random.between(0.0, FLUSH_EVERY),
                        gone: false,
                    }
                })
                .collect();
            Self {
                rate,
                connections,
                random,
                now: 0.0,
                written: 0.0,
            }
        }

        pub(crate) fn connections_left(&self) -> usize {
            self.connections.iter().filter(|c| !c.gone).count()
        }

        /// Runs on to `until`, in seconds, and returns the counter.
        pub(crate) fn run(&mut self, until: f64) -> u64 {
            while self.now < until {
                let now = self.now;
                self.now += STEP;
                let open = |c: &Connection| !c.gone && c.opens <= now;
                let receiving = self.connections.iter().filter(|c| open(c));
                let per_weight = self.rate / receiving.map(|c| c.weight).sum::<f64>();
                for i in 0..self.connections.len() {
                    let c = &mut self.connections[i];
                    if !open(c) {
                        continue;
                    }
                    let pieces = (c.buffer / PIECE).floor();
                    let got = (per_weight * c.weight * STEP).min(c.left);
                    c.buffer += got;
                    c.left -= got;
                    if c.left < 1.0 {
                        self.written += std::mem::take(&mut c.buffer);
                        c.flushed = now;
                        self.take_over(i);
                        continue;
                    }
                    let ticks = now >= c.tick;
                    if ticks {
                        c.tick += FLUSH_EVERY;
                    }
                    let held = (c.buffer / PIECE).floor();
                    let due = now >= c.flushed + FLUSH_EVERY && (held > pieces || ticks);
                    if due || held * PIECE >= WRITE as f64 {
                        self.written += held * PIECE;
                        c.buffer -= held * PIECE;
                        c.flushed = now;
                    }
                }
            }
            self.written.round() as u64
        }

        fn take_over(&mut self, i: usize) {
            let left = |c: &usize| self.connections[*c].left;
            let largest = (0..self.connections.len())
                .max_by(|a, b| left(a).total_cmp(&left(b)))
                .unwrap();
            let half = self.connections[largest].left / 2.0;
            if half < MIB as f64 {
                self.connections[i].gone = true;
                return;
            }
            self.connections[largest].left -= half;
            self.connections[i].left = half;
            self.connections[i].opens = self.now + self.random.between(0.02, 0.2);
        }
    }
}

use simulated::{Random, Transfer};

/// What the meter said about a [`Transfer`] at one reading.
#[derive(Debug, Clone, Copy)]
struct Seen {
    /// Seconds since the first reading.
    at: f64,
    /// Bytes per second on the link.
    rate: f64,
    speed: u64,
    eta: Option<u64>,
}

impl Seen {
    fn off(&self) -> f64 {
        (self.speed as f64 - self.rate).abs() / self.rate
    }
}

/// Reads a transfer every 100 ms, give or take 30, until one connection is left
/// (or until its end if it only has one), or until `until` seconds. `link` sets
/// the rate for a time.
fn watch(
    mut transfer: Transfer,
    total: f64,
    seed: u64,
    until: f64,
    link: impl Fn(f64, f64) -> f64,
) -> Vec<Seen> {
    let mut jitter = Random(!seed);
    let mut meter = SpeedMeter::new();
    let t0 = Instant::now();
    meter.sample(t0, 0);
    let steady = transfer.rate;
    let last = transfer.connections_left().min(2);
    let mut seen = Vec::new();
    for i in 1.. {
        let at = f64::from(i) * 0.1 + jitter.between(-0.03, 0.03);
        transfer.rate = link(at, steady);
        let downloaded = transfer.run(at);
        if transfer.connections_left() < last || at > until {
            break;
        }
        let speed = meter.sample(t0 + Duration::from_secs_f64(at), downloaded);
        let eta = meter.eta_secs(&Progress {
            downloaded,
            total: Some(total as u64),
            connections: 8,
        });
        seen.push(Seen {
            at,
            rate: transfer.rate,
            speed,
            eta,
        });
    }
    seen
}

/// A transfer picked by `seed`, of a rate between `low` and `high`, that takes
/// 90 s to 4 minutes over so many connections, and what the meter says.
fn simulate(
    seed: u64,
    (low, high): (f64, f64),
    connections: RangeInclusive<u8>,
    until: f64,
    link: impl Fn(f64, f64) -> f64,
) -> Vec<Seen> {
    let mut random = Random(seed);
    let rate = random.scale(low, high);
    let (least, most) = connections.into_inner();
    let count = random.between(least.into(), f64::from(most) + 1.0) as usize;
    let total = rate * random.between(90.0, 240.0);
    let transfer = Transfer::new(rate, count, total, random);
    watch(transfer, total, seed, until, link)
}

fn after(seen: &[Seen], secs: f64) -> &[Seen] {
    &seen[seen.partition_point(|s| s.at < secs)..]
}

/// Runs `check` for this many seeds, on eight threads.
fn each_seed(seeds: u64, check: impl Fn(u64) + Sync) {
    let check = &check;
    std::thread::scope(|scope| {
        for first in 0..8 {
            scope.spawn(move || {
                for seed in (first..seeds).step_by(8) {
                    check(seed);
                }
            });
        }
    });
}

/// Rates of a steady link, in bytes per second.
const USUAL: (f64, f64) = (200e3, 100e6);
/// Where a write is a large part of what arrives in a few seconds.
const SLOW: (f64, f64) = (200e3, 2e6);

/// Until one connection is left: the speed is right from 15 s on, and the time
/// left moves with the time that passes from 30 s on.
fn assert_simulated_steady(rates: (f64, f64), connections: RangeInclusive<u8>) {
    each_seed(200, |seed| {
        let seen = simulate(seed, rates, connections.clone(), f64::INFINITY, |_, r| r);
        for s in after(&seen, 15.0) {
            assert!(s.speed > 0 && s.off() < 0.15, "{seed}: {s:?}");
        }
        let seen = after(&seen, 30.0);
        // The first reading at least a second later.
        let mut later = seen.iter().peekable();
        for a in seen {
            while later.next_if(|b| b.at < a.at + 1.0).is_some() {}
            let Some(b) = later.peek() else { break };
            let was = a.eta.unwrap() as f64;
            let moved = (b.eta.unwrap() as f64 - (was - (b.at - a.at))).abs();
            // Whole seconds are shown, so one more is only rounding.
            assert!(moved <= was * 0.20 + 1.0, "{seed}: {a:?} {b:?}");
        }
    });
}

#[test]
fn steady_transfers_read_within_15_percent_and_time_left_moves_under_20_percent_a_second() {
    assert_simulated_steady(USUAL, 1..=8);
}

#[test]
fn slow_transfers_over_eight_connections_are_as_steady() {
    assert_simulated_steady(SLOW, 8..=8);
}

#[test]
fn time_left_on_slow_transfers_is_within_40_percent_of_the_truth_from_15_s_on() {
    each_seed(60, |seed| {
        let seen = simulate(seed, SLOW, 1..=8, f64::INFINITY, |_, rate| rate);
        let end = seen.last().unwrap().at;
        for s in after(&seen, 15.0).iter().take_while(|s| s.at < 45.0) {
            // The last connection is done a little later than this.
            let truth = end - s.at;
            let off = (s.eta.unwrap() as f64 - truth).abs() / truth;
            assert!(off < 0.40, "{seed}: {s:?}, wanted {truth}");
        }
    });
}

#[test]
fn transfers_of_100_to_200_kb_s_read_within_20_percent_after_15_s_and_never_0() {
    each_seed(60, |seed| {
        let seen = simulate(seed, (100e3, 200e3), 1..=8, f64::INFINITY, |_, rate| rate);
        for s in after(&seen, 15.0) {
            assert!(s.speed > 0 && s.off() < 0.20, "{seed}: {s:?}");
        }
    });
}

#[test]
fn a_40_s_stall_reads_0_when_promised_and_speed_is_right_10_s_after_it() {
    each_seed(200, |seed| {
        // The slow ones as well as all.
        for rates in [SLOW, USUAL] {
            let seen = simulate(seed, rates, 1..=8, 125.0, |at, rate| {
                if (50.0..90.0).contains(&at) {
                    0.0
                } else {
                    rate
                }
            });
            // 5 s, and the half second in which what is held is written. One
            // reading more, as a write counts from when it is seen.
            for s in after(&seen, 55.65).iter().take_while(|s| s.at < 89.0) {
                assert_eq!((s.speed, s.eta), (0, None), "{seed}: {s:?}");
            }
            // Not close to 0 first and then a jump.
            for s in after(&seen, 92.0).iter() {
                assert!(s.off() < 0.35, "{seed}: {s:?}");
            }
            for s in after(&seen, 100.0).iter() {
                assert!(s.off() < 0.15, "{seed}: {s:?}");
            }
        }
    });
}

#[test]
fn a_second_stall_shows_as_soon_as_the_first() {
    // 1 MiB/s, still from 20 s to 60 s and from 62 s on.
    let counter = |ms: u64| (ms.min(20_000) + ms.clamp(60_000, 62_000) - 60_000) * MIB / 1000;
    for r in from(&feed(every(100, 110_000), 1000 * MIB, counter), 67_000) {
        assert_eq!(r.speed, 0, "{r:?}");
    }
}

#[test]
fn a_limit_that_changes_half_way_reads_right_within_5_s_and_never_0() {
    each_seed(200, |seed| {
        let factor = Random(!seed).scale(0.25, 4.0);
        let seen = simulate(seed, (500e3, 100e6), 1..=8, 95.0, |at, rate| {
            if at < 45.0 { rate } else { rate * factor }
        });
        for s in after(&seen, 15.0) {
            assert!(s.speed > 0, "{seed}: {s:?}");
            if s.at >= 50.0 {
                assert!(s.off() < 0.15, "{seed}: {s:?}");
            }
        }
    });
}

/// How far the time left is from what the shown speed would need, as a share
/// of the latter. A time left that isn't shown counts as far off.
fn contradiction(speed: u64, eta: Option<u64>, left: u64) -> f64 {
    let wanted = left as f64 / speed as f64;
    eta.map_or(f64::INFINITY, |eta| (eta as f64 - wanted).abs() / wanted)
}

/// `RATE` that turns into `rate` at `turn`.
fn turning(turn: u64, rate: u64) -> impl Fn(u64) -> u64 {
    move |ms| (ms.min(turn) * RATE + ms.saturating_sub(turn) * rate) / 1000
}

#[test]
fn time_left_agrees_with_the_speed_10_s_after_a_change_by_a_factor_of_8() {
    let turn = 60_000;
    for rate in [RATE * 8, RATE / 8] {
        for step in [100, 250, 1000] {
            let total = turn / 1000 * RATE + 300 * rate;
            let readings = feed(every(step, 180_000), total, turning(turn, rate));
            for r in from(&readings, turn + 10_000) {
                let off = contradiction(r.speed, r.eta, total - r.downloaded);
                assert!(
                    off < 0.25,
                    "every {step} ms, to {rate}: {r:?}, off by {off}"
                );
                let truth = (total - r.downloaded) / rate;
                assert!(
                    off_by(r.eta.unwrap(), truth) < 0.25,
                    "{r:?}, wanted {truth}"
                );
            }
        }
    }
}

#[test]
fn time_left_on_simulated_transfers_agrees_with_the_speed_10_s_after_a_change() {
    let turn = 45.0;
    for factor in [8.0, 0.125] {
        each_seed(200, |seed| {
            let mut random = Random(seed);
            let rate = random.scale(1e6, 50e6);
            let count = random.between(1.0, 9.0) as usize;
            let total = rate * turn + rate * factor * 120.0;
            let transfer = Transfer::new(rate, count, total, random);
            let seen = watch(transfer, total, seed, 100.0, |at, rate| {
                if at < turn { rate } else { rate * factor }
            });
            for s in after(&seen, turn + 10.0) {
                let left = (s.rate * (turn + 120.0 - s.at)) as u64;
                let off = contradiction(s.speed, s.eta, left);
                assert!(off < 0.25, "{seed}, x{factor}: {s:?}, off by {off}");
            }
        });
    }
}

#[test]
fn a_change_back_is_followed_as_soon() {
    // Eight times as fast for 15 s.
    let (up, down) = (60_000, 75_000);
    let total = 400 * RATE;
    let counter = |ms: u64| (ms + 7 * (ms.clamp(up, down) - up)) * RATE / 1000;
    let readings = feed(every(100, 200_000), total, counter);
    let agree = |readings: &[Reading]| {
        for r in readings {
            let off = contradiction(r.speed, r.eta, total - r.downloaded);
            assert!(off < 0.25, "{r:?}, off by {off}");
        }
    };
    let fast = from(&readings, up + 10_000);
    agree(&fast[..fast.partition_point(|r| r.ms <= down)]);
    agree(from(&readings, down + 10_000));
}

#[test]
fn a_few_seconds_at_another_speed_do_not_count_as_a_change() {
    let start = 60_000;
    let total = 400 * RATE;
    // 0, an eighth, a half, and three times the speed.
    for eighths in [0, 1, 4, 24] {
        for lasts in [1000, 2000, 3000, 4000] {
            let counter = |ms: u64| {
                let odd = ms.clamp(start, start + lasts) - start;
                ((ms - odd) * 8 + odd * eighths) * RATE / 8000
            };
            for r in from(&feed(every(100, 90_000), total, counter), start) {
                let truth = (total - r.downloaded) / RATE;
                let off = off_by(r.eta.unwrap(), truth);
                assert!(
                    off < 0.26,
                    "{eighths}/8 for {lasts} ms: {r:?}, wanted {truth}"
                );
            }
        }
    }
}

#[test]
fn time_left_on_an_uneven_link_moves_under_25_percent_a_reading() {
    each_seed(200, |seed| {
        // Another rate every second, up to 40% above or below the usual one.
        let seen = simulate(seed, USUAL, 1..=8, 85.0, |at, rate| {
            rate * Random(seed ^ (at as u64 * 7919)).between(0.6, 1.4)
        });
        for pair in after(&seen, 15.0).windows(2) {
            let (a, b) = (pair[0].eta.unwrap(), pair[1].eta.unwrap());
            assert!(off_by(b, a) < 0.25, "{seed}: {pair:?}");
        }
    });
}

#[test]
fn a_reading_from_a_little_earlier_than_the_one_before_is_taken_too() {
    // Nothing new for 3 s, which is when the speed starts to count as another
    // one, and then each reading is 100 ms before the last.
    let last = 20_000;
    let back = (last + 100..=last + 3000).rev().step_by(100);
    let counter = |ms: u64| ms.min(last) * RATE / 1000;
    let readings = feed(every(100, last).chain(back), 100 * RATE, counter);
    let back = from(&readings, last + 1);
    assert_eq!(back.len(), 30);
    for r in back {
        assert!(r.speed > 0 && r.eta.is_some(), "{r:?}");
    }
    for pair in back.windows(2) {
        assert!(pair[1].speed >= pair[0].speed, "{pair:?}");
    }
}
