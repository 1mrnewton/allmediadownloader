//! `SpeedMeter` over time, fed with made-up instants: nothing here sleeps.

#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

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
            assert!(r.speed < RATE / 2, "{r:?}");
        }
        if r.ms >= last + 5000 {
            assert_eq!((r.speed, r.eta), (0, None), "{r:?}");
        }
    }
}

#[test]
fn after_a_60_s_stall_speed_is_back_in_5_s_and_time_left_in_2_s() {
    let counter = |ms: u64| (ms.min(20_000) + ms.saturating_sub(80_000)) * RATE / 1000;
    for r in feed(every(100, 100_000), 200 * RATE, counter) {
        assert!(r.speed <= RATE + RATE / 1000, "{r:?}");
        if r.ms > 85_000 {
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
    // all wait off the debt until the next round. Rounds of small writes and
    // of the engine's own.
    for (write, period) in [(64 * KIB, 2600), (256 * KIB, 10_500)] {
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
    // A limit that starts up: two writes 5 s apart, then one every 1.5 s.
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

/// The engine's default write, and the usual number of connections.
const WRITE: u64 = 256 * KIB;
const EIGHT: u64 = 8 * WRITE;

/// Checks readings of a transfer that is steady but for its writes and ends
/// at `end` ms: the speed is within `speed_off` of `rate`, and the time left
/// within `eta_off` of the real one, or `secs_off` seconds if that is more.
fn assert_steady(
    readings: &[Reading],
    end: u64,
    rate: f64,
    speed_off: f64,
    (eta_off, secs_off): (f64, f64),
) {
    assert!(!readings.is_empty());
    for r in readings {
        let off = (r.speed as f64 - rate).abs() / rate;
        assert!(off <= speed_off, "{r:?}, wanted {rate}");
        let truth = (end - r.ms) as f64 / 1000.0;
        let off = (r.eta.unwrap() as f64 - truth).abs();
        assert!(
            off <= secs_off.max(truth * eta_off),
            "{r:?}, wanted {truth}"
        );
    }
}

/// The bytes written by `ms`: each connection writes once every so many ms, its
/// first write one period after its start.
fn written(connections: &[(u64, u64)], ms: u64) -> u64 {
    let writes = |&(start, period): &(u64, u64)| ms.saturating_sub(start) / period;
    connections.iter().map(writes).sum::<u64>() * WRITE
}

fn from(readings: &[Reading], ms: u64) -> &[Reading] {
    &readings[readings.partition_point(|r| r.ms < ms)..]
}

#[test]
fn eight_writes_together_read_within_2_percent_and_time_left_within_2_percent_or_1_s_to_the_end() {
    for period in [2100, 10_500] {
        let end = 40 * period;
        let readings = feed(every(100, end - 100), 40 * EIGHT, |ms| ms / period * EIGHT);
        let rate = EIGHT as f64 * 1000.0 / period as f64;
        let settled = from(&readings, period + 1000);
        assert_steady(settled, end, rate, 0.02, (0.02, 1.0));
        // Between two writes as well, about a second at a time.
        for pair in settled.windows(2) {
            let (a, b) = (pair[0].eta.unwrap(), pair[1].eta.unwrap());
            assert!(b <= a + 1 && a <= b + 2, "{pair:?}");
        }
    }
}

#[test]
fn seven_writes_and_a_late_eighth_every_10_5_s_read_within_5_percent_from_the_third_round() {
    let period = 10_500;
    let mut connections = [(300, period); 8];
    connections[7].0 += 500;
    let end = 800 + 40 * period;
    let counter = |ms| written(&connections, ms);
    let readings = feed(every(100, end - 1000), 40 * EIGHT, counter);
    let rate = EIGHT as f64 * 1000.0 / period as f64;
    let settled = from(&readings, 3 * period + 800);
    assert_steady(settled, end, rate, 0.05, (0.05, 2.0));
}

#[test]
fn one_write_every_13_s_reads_within_1_percent_and_time_left_within_2_percent_or_2_s_to_the_end() {
    let end = 40 * 13_000;
    let readings = feed(every(100, end - 100), 40 * WRITE, |ms| ms / 13_000 * WRITE);
    let settled = from(&readings, 14_000);
    assert_steady(settled, end, WRITE as f64 / 13.0, 0.01, (0.02, 2.0));
}

/// Transfers whose connections each keep a steady pace, but not the same one
/// or not in step.
fn out_of_step() -> [Vec<(u64, u64)>; 6] {
    let together = |periods: &[u64]| periods.iter().map(|p| (0, *p)).collect::<Vec<_>>();
    let starts = [1859, 9333, 2556, 4208, 4664, 4467, 6873, 4514];
    [
        together(&[8400, 9000, 9600, 10_200, 10_800, 11_400, 12_000, 12_600]),
        together(&[
            10_000, 10_150, 10_300, 10_450, 10_600, 10_750, 10_900, 11_050,
        ]),
        starts.map(|start| (start, 10_486)).to_vec(),
        together(&[3360, 3600, 3840, 4080, 4320, 4560, 4800, 5040]),
        together(&[1680, 1800, 1920, 2040, 2160, 2280, 2400, 2520]),
        together(&[4200, 4800, 5400, 6000]),
    ]
}

#[test]
fn writes_out_of_step_read_within_5_percent_and_time_left_within_5_after_40_s() {
    for connections in out_of_step() {
        let rate: f64 = connections
            .iter()
            .map(|(_, period)| WRITE as f64 * 1000.0 / *period as f64)
            .sum();
        let total = (rate * 800.0) as u64;
        let counter = |ms| written(&connections, ms);
        let readings = feed(every(100, 600_000), total, counter);
        for pair in from(&readings, 40_000).windows(2) {
            let r = pair[1];
            let off = (r.speed as f64 - rate).abs() / rate;
            assert!(off < 0.05, "{connections:?}: {r:?}, wanted {rate}");
            let (a, b) = (pair[0].eta.unwrap(), r.eta.unwrap());
            let truth = (total - r.downloaded) as f64 / rate;
            let off = (b as f64 - truth).abs() / truth;
            assert!(off < 0.05, "{connections:?}: {r:?}, wanted {truth}");
            // One write that lands early hardly moves it.
            assert!(off_by(b, a) < 0.03, "{connections:?}: {pair:?}");
        }
    }
}

#[test]
fn writes_out_of_step_never_read_0_from_the_first_on() {
    for connections in out_of_step() {
        let counter = |ms| written(&connections, ms);
        for r in feed(every(100, 600_000), u64::MAX, counter) {
            assert!(r.downloaded == 0 || r.speed > 0, "{connections:?}: {r:?}");
        }
    }
}

#[test]
fn sampled_once_a_second_writes_2_1_s_apart_read_within_20_and_2_6_s_within_15_percent() {
    // A reading a second late moves a write by half its period.
    for (period, bound) in [(2100, 0.20), (2600, 0.15)] {
        let counter = |ms: u64| ms / period * EIGHT;
        let rate = EIGHT * 1000 / period;
        for r in from(&feed(every(1000, 600_000), 900 * EIGHT, counter), 30_000) {
            assert!(off_by(r.speed, rate) < bound, "{r:?}, wanted {rate}");
        }
    }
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

#[test]
fn a_stall_at_512_kib_s_halves_in_11_s_and_reads_0_within_17_s() {
    // 8 MiB take 16 s at this rate.
    let last = 60_000;
    let connections = [(0, 4000), (500, 4000), (1700, 4000), (2900, 4000)];
    let counter = |ms: u64| written(&connections, ms.min(last)) * 2;
    let readings = feed(every(100, 80_000), 1000 * EIGHT, counter);
    for r in from(&readings, last + 11_000) {
        assert!(r.speed < 256 * KIB, "{r:?}");
    }
    for r in from(&readings, last + 17_000) {
        assert_eq!((r.speed, r.eta), (0, None), "{r:?}");
    }
}

#[test]
fn the_last_of_eight_connections_never_reads_0_between_its_writes() {
    // Seven are done after 60 s. The eighth goes on, one write every 12 s.
    let connections = [0, 1500, 3000, 4500, 6000, 7500, 9000, 10_500].map(|start| (start, 12_000));
    let counter =
        |ms: u64| written(&connections[1..], ms.min(60_000)) + written(&connections[..1], ms);
    let readings = feed(every(100, 144_000), 1000 * EIGHT, counter);
    for r in from(&readings, 14_000) {
        assert!(r.speed > 0 && r.eta.is_some(), "{r:?}");
    }
}

#[test]
fn a_stall_after_writes_13_s_apart_reads_0_within_30_s() {
    let last = 65_000;
    let counter = |ms: u64| ms.min(last) / 13_000 * WRITE;
    for r in feed(every(100, 120_000), 100 * WRITE, counter) {
        if r.ms >= last + 30_000 {
            assert_eq!((r.speed, r.eta), (0, None), "{r:?}");
        }
    }
}

#[test]
fn a_stall_reads_0_within_30_s_however_far_apart_the_writes_were() {
    let last = 100_000;
    let counter = |ms: u64| ms.min(last) / 25_000 * WRITE;
    for r in feed(every(100, 160_000), 100 * WRITE, counter) {
        if r.ms >= 25_000 && r.ms < last {
            assert!(r.speed > 0, "{r:?}");
        }
        if r.ms >= last + 30_000 {
            assert_eq!((r.speed, r.eta), (0, None), "{r:?}");
        }
    }
}
