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

#[test]
fn the_seed_is_the_median_so_an_odd_interval_in_it_does_not_skew_the_period() {
    let mut g = PictureGaps::new();
    // the seed holds one half and one one-and-a-half period interval
    let mut t = 1e9;
    g.note(1, t as u64);
    for i in 0..SEED_INTERVALS as u32 {
        t += match i {
            3 => 0.5 * P,
            4 => 1.5 * P,
            _ => P,
        };
        g.note(2 + i, t as u64);
    }
    assert!(
        (g.period_ns().unwrap() - P).abs() < 2.0,
        "{:?}",
        g.period_ns()
    );
    feed(&mut g, &steady(2 + SEED_INTERVALS as u32, t + P, P, 50));
    assert_eq!(g.missing(), 0);
}

#[test]
fn the_period_follows_a_source_that_changes_slowly_but_not_a_sequence_gap() {
    let (mut g, s, t) = seeded();
    // 2000 frames at 1 % longer: the period follows
    feed(&mut g, &steady(s, t, P * 1.01, 2_000));
    assert!(
        (g.period_ns().unwrap() / (P * 1.01) - 1.0).abs() < 1e-4,
        "{:?}",
        g.period_ns()
    );
    // intervals of two periods with a sequence step of two leave it where it is
    let (mut g, s, t) = seeded();
    let frames: Vec<(u32, f64)> = (0..200u32)
        .map(|i| (s + 2 * i, t + 2.0 * f64::from(i) * P))
        .collect();
    feed(&mut g, &frames);
    assert!(
        (g.period_ns().unwrap() - P).abs() < 2.0,
        "{:?}",
        g.period_ns()
    );
    // nor does an interval that held a missing picture
    let (mut g, s, t) = seeded();
    for k in 0..50u32 {
        let base = t + f64::from(k) * 3.0 * P;
        feed(
            &mut g,
            &[(s + 2 * k, base), (s + 2 * k + 1, base + 2.0 * P)],
        );
    }
    assert!(
        (g.period_ns().unwrap() - P).abs() < 2.0,
        "{:?}",
        g.period_ns()
    );
}

#[test]
fn a_repeated_sequence_number_is_a_new_start_not_a_picture() {
    let (mut g, s, t) = seeded();
    feed(
        &mut g,
        &[
            (s, t),
            (s, t + P),
            (s + 1, t + 2.0 * P),
            (s + 2, t + 3.0 * P),
        ],
    );
    assert_eq!(g.missing(), 0);
}

#[test]
fn a_new_start_settles_what_waited() {
    // a missing picture waits for the next interval; a step back, or a time that did not
    // advance, counts it instead of reading an interval across the break
    for (seq, dt) in [(0u32, 3.0), (2, 2.0)] {
        let (mut g, s, t) = seeded();
        g.note(s, (t + P) as u64); // one picture missing, waiting
        let next = if seq == 0 { s.wrapping_sub(5) } else { s + 1 };
        let time = if seq == 0 { t + dt * P } else { t + P };
        g.note(next, time as u64);
        assert_eq!(g.missing(), 1, "{seq}");
    }
}

#[test]
fn only_the_part_a_short_interval_cancels_is_no_loss() {
    // one picture lost and the next frame a period late (two missing), then a frame right
    // behind it: the late one cancels, the lost one stays
    let (mut g, s, t) = seeded();
    feed(&mut g, &[(s, t + 2.0 * P), (s + 1, t + 2.1 * P)]);
    feed(&mut g, &steady(s + 2, t + 3.0 * P, P, 5));
    assert_eq!(g.missing(), 1);
    // an early frame, then an interval with two missing: one of them is the early frame's
    let (mut g, s, t) = seeded();
    feed(&mut g, &[(s, t - 0.6 * P), (s + 1, t + 2.0 * P)]);
    feed(&mut g, &steady(s + 2, t + 3.0 * P, P, 5));
    assert_eq!(g.missing(), 1);
}

#[test]
fn a_huge_forward_sequence_step_is_a_new_start() {
    let (mut g, s, t) = seeded();
    g.note(s, (t + P) as u64); // waiting: one missing
    g.note(s + MAX_STEP + 1, (t + 2.0 * P) as u64);
    assert_eq!(
        g.missing(),
        1,
        "settled by the new start, not cancelled by a huge negative"
    );
    let (mut g, s, t) = seeded();
    g.note(s, (t + P) as u64);
    g.note(s + MAX_STEP, (t + 2.0 * P) as u64);
    assert_eq!(
        g.missing(),
        0,
        "read as an interval: the step covers the missing picture"
    );
}
