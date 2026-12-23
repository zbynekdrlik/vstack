use super::*;
use crate::qpsk_marker::{av_offset_candidates, cluster_offset_ms, AvOffset};

/// 23.12.2026 05:16 CET, on the grid.
const START_NS: i64 = 1_797_999_360_000_000_000;
/// The sound's way into the recording, and the picture's without the wait (ms).
const SOUND_MS: f64 = 1100.0;
const PICTURE_MS: f64 = 1050.0;

/// A release test: cam2's display `ppm` fast, a marker every 30 numbers a varying while after its
/// flip, recorded at 30 fps from `from_s` on.
struct Rig {
    flips: HashMap<u32, i64>,
    emit_log: Vec<(u8, u32, i64)>,
    audio: Vec<(f64, u8)>,
    ticks: Vec<(u32, f64)>,
}

fn rig(ppm: f64, from_s: f64, secs: f64, wrap_ms: f64) -> Rig {
    let period = GRID_NS / (1.0 + ppm * 1e-6);
    let flip = |n: u32| START_NS + (f64::from(n) * period).round() as i64;
    let first = (from_s * 60.0) as u32;
    let last = first + (secs * 60.0) as u32;
    let zero_ns = START_NS + (from_s * 1e9) as i64;
    let mut r = Rig {
        flips: HashMap::new(),
        emit_log: Vec::new(),
        audio: Vec::new(),
        ticks: Vec::new(),
    };
    // a picture goes out in the first slot at least this long after its flip
    let ready = GRID_NS - wrap_ms * 1e6;
    let mut by_slot: HashMap<i64, u32> = HashMap::new();
    for n in first..last {
        r.flips.insert(n, flip(n));
        let slot = (((flip(n) - START_NS) as f64 + ready) / GRID_NS).ceil() as i64;
        let newest = by_slot.entry(slot).or_insert(n);
        *newest = n.max(*newest);
        if n % 30 == 0 {
            // 0 to 16 ms after the flip, evenly
            let emit = flip(n) + i64::from(n / 30 % 17) * 1_000_000;
            r.emit_log.push((n as u8, n, emit));
            let heard_s = (emit - zero_ns) as f64 / 1e9 + SOUND_MS / 1000.0;
            r.audio.push((heard_s, n as u8));
        }
    }
    for (slot, n) in by_slot {
        if slot % 2 == 0 {
            let slot_ns = START_NS as f64 + slot as f64 * GRID_NS;
            let at_ms = (slot_ns - zero_ns as f64 - ready) / 1e6 + PICTURE_MS;
            r.ticks.push((n, at_ms / 1000.0));
        }
    }
    r.ticks.sort_by_key(|t| t.0);
    r
}

fn corrected(r: &Rig) -> AvOffset {
    let delays = PictureDelays::new(&r.ticks, &r.flips).expect("flips");
    let c = delays.candidates(&r.emit_log, &r.audio, &r.ticks);
    let c: Vec<f64> = c.into_iter().map(|c| c.0).collect();
    cluster_offset_ms(&c, 8, 50.0).expect("a cluster")
}

fn today(r: &Rig) -> AvOffset {
    let c = av_offset_candidates(&r.emit_log, &r.audio, &r.ticks);
    cluster_offset_ms(&c, 8, 50.0).expect("a cluster")
}

const MINUTES: [f64; 6] = [0.0, 180.0, 360.0, 540.0, 720.0, 900.0];

#[test]
fn a_display_17_ppm_off_no_longer_moves_the_value() {
    let mut walked = Vec::new();
    for from in MINUTES {
        let r = rig(17.0, from, 300.0, WRAP_PHASE_MS);
        let c = corrected(&r);
        let want = PICTURE_MS - SOUND_MS;
        assert!((c.offset_ms - want).abs() < 0.1, "from {from} s: {c:?}");
        assert!(c.mad_ms < 0.1, "from {from} s: {c:?}");
        assert!(c.matched > 550, "from {from} s: {c:?}");
        walked.push(today(&r).offset_ms);
    }
    let lo = walked.iter().copied().fold(f64::MAX, f64::min);
    let hi = walked.iter().copied().fold(f64::MIN, f64::max);
    assert!(hi - lo > 8.0, "today's value walks: {walked:?}");
}

/// The wait rises with the fast display and falls once, at the step: every delay stays level.
#[test]
fn the_step_inside_a_recording_leaves_one_level() {
    let r = rig(17.0, 900.0, 300.0, WRAP_PHASE_MS);
    let delays = PictureDelays::new(&r.ticks, &r.flips).unwrap();
    assert!(delays.last_wait_ms < delays.first_wait_ms, "holds the step");
    let first = delays.delays[&r.ticks[0].0].1;
    for (t, (_, d)) in &delays.delays {
        assert!((d - first).abs() < 0.1, "number {t}: {d}, not {first}");
    }
}

#[test]
fn the_wait_is_a_refresh_after_the_step_and_nothing_before_it() {
    let wait = |phase_ms: f64| slot_wait_ms(START_NS + (phase_ms * 1e6) as i64);
    assert!(wait(WRAP_PHASE_MS - 0.01) < 0.02);
    assert!((wait(WRAP_PHASE_MS - 5.0) - 5.0).abs() < 0.001);
    assert!((wait(WRAP_PHASE_MS + 1.0) - (GRID_MS - 1.0)).abs() < 0.001);
}

/// A camera that really is one refresh late must show, also with every picture near the step.
#[test]
fn a_real_jump_of_one_refresh_stays_visible() {
    for phase_ns in [5_000_000, 14_500_000, 15_900_000] {
        let mut r = rig(0.0, 0.0, 60.0, WRAP_PHASE_MS);
        for t in r.ticks.iter_mut().filter(|t| t.0 >= 2000) {
            t.1 += GRID_MS / 1000.0;
        }
        for f in r.flips.values_mut() {
            *f += phase_ns;
        }
        let delays = PictureDelays::new(&r.ticks, &r.flips).unwrap();
        let at = |i: usize| delays.delays[&r.ticks[i].0].1;
        let step = at(r.ticks.len() - 1) - at(0);
        assert!((step - GRID_MS).abs() < 0.01, "at {phase_ns} ns: {step}");
    }
}

/// The painter counts from 0 in every session, so another session's log holds the same numbers.
#[test]
fn another_sessions_painter_log_gives_nothing() {
    let r = rig(17.0, 0.0, 60.0, WRAP_PHASE_MS);
    let earlier = |ns: i64| {
        let flips = r.flips.iter().map(|(&n, &f)| (n, f - ns)).collect();
        PictureDelays::new(&r.ticks, &flips)
            .unwrap()
            .candidates(&r.emit_log, &r.audio, &r.ticks)
            .len()
    };
    assert_eq!(earlier(3_600_000_000_000), 0);
    assert!(earlier(0) > 100);
}

#[test]
fn only_markers_inside_the_window_count() {
    let r = rig(17.0, 0.0, 60.0, WRAP_PHASE_MS);
    let delays = PictureDelays::new(&r.ticks, &r.flips).unwrap();
    let window: Vec<(u32, f64)> = r
        .ticks
        .iter()
        .copied()
        .filter(|t| (601..=1201).contains(&t.0))
        .collect();
    let numbers: std::collections::BTreeSet<u32> = delays
        .candidates(&r.emit_log, &r.audio, &window)
        .iter()
        .map(|c| c.1)
        .collect();
    let (first, last) = (window[0].0, window[window.len() - 1].0);
    let want: Vec<u32> = (first..=last).filter(|n| n % 30 == 0).collect();
    assert_eq!(numbers.into_iter().collect::<Vec<_>>(), want);
}

#[test]
fn a_marker_pairs_with_the_nearest_shown_number_only() {
    let delays = PictureDelays {
        base_ns: 0,
        delays: HashMap::from([(10, (1, 1.0)), (14, (2, 2.0)), (30, (3, 3.0))]),
        first_wait_ms: 0.0,
        last_wait_ms: 0.0,
    };
    let ticks = [(10, 0.0), (14, 0.1), (20, 0.2), (30, 0.3)];
    let near = |n| delays.near(&ticks, n).map(|(_, delay)| delay);
    assert_eq!(near(9), None, "before the first shown number");
    assert_eq!(near(10), Some(1.0));
    assert_eq!(near(11), Some(1.0));
    assert_eq!(near(12), Some(2.0), "in the middle: the later one");
    assert_eq!(near(13), Some(2.0));
    assert_eq!(near(20), None, "shown, but not in the painter's log");
    assert_eq!(near(24), None, "20 has no delay");
    assert_eq!(near(26), Some(3.0), "4 away");
    assert_eq!(near(25), None, "5 away");
    assert_eq!(near(31), None, "past the last shown number");
}

#[test]
fn numbers_missing_in_the_painters_log_give_nothing() {
    let r = rig(17.0, 0.0, 20.0, WRAP_PHASE_MS);
    assert_eq!(PictureDelays::new(&r.ticks, &HashMap::new()), None);
    assert_eq!(PictureDelays::new(&[], &r.flips), None);
}

#[test]
fn a_marker_a_second_from_its_flip_is_another_sessions() {
    let ticks = [(10, 0.0)];
    let delays = PictureDelays::new(&ticks, &HashMap::from([(10, START_NS)])).unwrap();
    let pairs = |after_ns: i64| {
        let emit_log = [(10, 10, START_NS + after_ns)];
        delays.candidates(&emit_log, &[(0.0, 10)], &ticks).len()
    };
    assert_eq!(pairs(999_999_999), 1);
    assert_eq!(pairs(1_000_000_000), 0);
}
