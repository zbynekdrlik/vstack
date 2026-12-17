use super::*;

const P: f64 = 16_666_667.0; // 60 fps

/// Feed frames at the given times (ns), sequence +1 each unless `seq` says otherwise.
fn feed(g: &mut PictureGaps, frames: &[(u32, f64)]) {
    for &(seq, t) in frames {
        g.note(seq, t as u64);
    }
}

/// `n` frames from `seq0` at `t0`, one every `period`.
fn steady(seq0: u32, t0: f64, period: f64, n: u32) -> Vec<(u32, f64)> {
    (0..n)
        .map(|i| (seq0 + i, t0 + f64::from(i) * period))
        .collect()
}

fn seeded() -> (PictureGaps, u32, f64) {
    let mut g = PictureGaps::new();
    feed(&mut g, &steady(1, 1e9, P, 40));
    (g, 41, 1e9 + 40.0 * P)
}

#[test]
fn the_period_is_seeded_from_the_first_intervals() {
    let mut g = PictureGaps::new();
    feed(&mut g, &steady(1, 1e9, P, SEED_INTERVALS as u32));
    assert_eq!(g.period_ns(), None);
    g.note(
        SEED_INTERVALS as u32 + 1,
        (1e9 + SEED_INTERVALS as f64 * P) as u64,
    );
    assert!(
        (g.period_ns().unwrap() - P).abs() < 2.0,
        "{:?}",
        g.period_ns()
    );
}

#[test]
fn a_source_clock_119_ppm_slow_loses_nothing_in_an_hour() {
    let mut g = PictureGaps::new();
    feed(&mut g, &steady(1, 1e9, P * (1.0 + 119e-6), 216_000));
    assert_eq!(g.missing(), 0);
    let p = g.period_ns().unwrap();
    assert!((p / P - 1.0 - 119e-6).abs() < 2e-6, "{p}");
}

#[test]
fn one_missing_picture_counts_once_the_next_interval_settles_it() {
    let (mut g, s, t) = seeded();
    g.note(s, (t + P) as u64); // one period skipped, sequence +1
    assert_eq!(g.missing(), 0, "not settled yet");
    g.note(s + 1, (t + 2.0 * P) as u64);
    assert_eq!(g.missing(), 1);
}

#[test]
fn a_frame_a_whole_period_late_is_no_loss() {
    let (mut g, s, t) = seeded();
    feed(&mut g, &[(s, t + P), (s + 1, t + P + 1e5)]);
    feed(&mut g, &steady(s + 2, t + 2.0 * P, P, 10));
    assert_eq!(g.missing(), 0);
}

#[test]
fn a_frame_early_then_one_late_is_no_loss() {
    let (mut g, s, t) = seeded();
    // the frame due at t comes 0.6 P early, the one after it 0.6 P late
    feed(&mut g, &[(s, t - 0.6 * P), (s + 1, t + 1.6 * P)]);
    feed(&mut g, &steady(s + 2, t + 2.0 * P, P, 10));
    assert_eq!(g.missing(), 0);
}

#[test]
fn a_stall_of_nine_periods_is_nine_pictures() {
    let (mut g, s, t) = seeded();
    feed(&mut g, &steady(s, t + 9.0 * P, P, 5));
    assert_eq!(g.missing(), 9);
}

#[test]
fn a_sequence_gap_is_not_counted_again() {
    // the device's own count of skipped frames is `capture_dropped`
    let (mut g, s, t) = seeded();
    feed(&mut g, &steady(s + 2, t + 2.0 * P, P, 5));
    assert_eq!(g.missing(), 0);
}

#[test]
fn jitter_under_half_a_period_never_counts() {
    let (mut g, s, t) = seeded();
    let frames: Vec<(u32, f64)> = (0..600u32)
        .map(|i| {
            let wobble = if i % 2 == 0 { 0.45 } else { -0.45 } * P;
            (s + i, t + f64::from(i) * P + wobble)
        })
        .collect();
    feed(&mut g, &frames);
    assert_eq!(g.missing(), 0);
}

#[test]
fn frames_without_a_timestamp_or_out_of_order_are_skipped() {
    let (mut g, s, t) = seeded();
    g.note(s, 0); // no timestamp: no interval
    g.note(s + 1, (t + P) as u64);
    g.note(s, (t + 2.0 * P) as u64); // a sequence step back: a new start
    g.note(s + 1, (t + 3.0 * P) as u64);
    g.note(s + 2, (t + 3.0 * P) as u64); // a time that did not advance
    g.note(s + 3, (t + 4.0 * P) as u64);
    g.note(s + 4, (t + 5.0 * P) as u64);
    assert_eq!(g.missing(), 0);
}
