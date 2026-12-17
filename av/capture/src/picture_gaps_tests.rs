use super::*;

const P: f64 = 16_666_667.0; // 60 fps

/// Feed frames at the given times (ns).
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

/// A 60 fps stream after 40 frames on time: the next frame's sequence and slot time.
fn running() -> (PictureGaps, u32, f64) {
    let mut g = PictureGaps::new(Some(P));
    feed(&mut g, &steady(1, 1e9, P, 40));
    (g, 41, 1e9 + 40.0 * P)
}

/// Run `n` more frames on time from `seq` at `t` and return the count.
fn settle(g: &mut PictureGaps, seq: u32, t: f64, n: u32) -> u64 {
    feed(g, &steady(seq, t, P, n));
    g.missing()
}

#[test]
fn a_source_clock_119_ppm_slow_loses_nothing_in_an_hour() {
    let mut g = PictureGaps::new(Some(P));
    feed(&mut g, &steady(1, 1e9, P * (1.0 + 119e-6), 216_000));
    assert_eq!(g.missing(), 0);
    let p = g.period_ns().unwrap();
    assert!((p / P - 1.0 - 119e-6).abs() < 5e-6, "{p}");
}

#[test]
fn one_missing_picture_counts_once_confirmed_and_held() {
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s, t + P, P, CONFIRM as u32 + 1));
    assert_eq!(g.missing(), 0, "held");
    assert_eq!(settle(&mut g, s + 4, t + 5.0 * P, HOLD as u32), 1);
}

#[test]
fn a_stall_of_nine_periods_is_nine_pictures() {
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s, t + 9.0 * P, P, 5));
    assert_eq!(settle(&mut g, s + 5, t + 14.0 * P, 100), 9);
}

#[test]
fn late_frames_and_the_delays_behind_them_are_no_loss() {
    // (lateness of the frame due at t, of the one after it), in periods
    for (a, b) in [(1.0, 0.0), (0.6, 0.3), (0.55, 0.52), (0.7, 0.6), (0.9, 0.7)] {
        let (mut g, s, t) = running();
        feed(&mut g, &[(s, t + a * P), (s + 1, t + (1.0 + b) * P)]);
        assert_eq!(settle(&mut g, s + 2, t + 2.0 * P, 100), 0, "{a} {b}");
    }
}

#[test]
fn a_stall_whose_frames_come_back_to_back_is_no_loss() {
    // three frames held up 1.5 periods and delivered together, then on time again
    let (mut g, s, t) = running();
    feed(
        &mut g,
        &[
            (s, t + 1.5 * P),
            (s + 1, t + 1.5 * P + 1e5),
            (s + 2, t + 1.5 * P + 2e5),
        ],
    );
    assert_eq!(settle(&mut g, s + 3, t + 3.0 * P, 100), 0);
}

#[test]
fn an_early_frame_then_a_late_one_is_no_loss() {
    let (mut g, s, t) = running();
    feed(&mut g, &[(s, t - 0.6 * P), (s + 1, t + 1.6 * P)]);
    assert_eq!(settle(&mut g, s + 2, t + 2.0 * P, 100), 0);
}

#[test]
fn a_sequence_gap_is_not_counted_again() {
    // the device's own count of skipped frames is `capture_dropped`
    let (mut g, s, t) = running();
    assert_eq!(settle(&mut g, s + 2, t + 2.0 * P, 100), 0);
}

#[test]
fn jitter_under_half_a_period_never_counts() {
    let (mut g, s, t) = running();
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
fn a_rate_change_relocks_and_drops_what_it_raised() {
    for to in [2.0, 2.5, 1.2, 0.5] {
        let (mut g, s, t) = running();
        feed(&mut g, &steady(s, t, P * to, 600));
        assert_eq!(g.missing(), 0, "to {to} P");
        let p = g.period_ns().unwrap();
        assert!((p / (P * to) - 1.0).abs() < 0.01, "to {to}: {p}");
        // and a real loss on the new rate still counts
        let s2 = s + 600;
        let t2 = t + 600.0 * P * to;
        feed(&mut g, &steady(s2, t2 + 3.0 * P * to, P * to, 100));
        assert_eq!(g.missing(), 3, "to {to}");
    }
}

#[test]
fn compressed_start_up_intervals_do_not_count() {
    let mut g = PictureGaps::new(Some(P));
    feed(&mut g, &steady(1, 1e9, P / 2.0, 10));
    let t = 1e9 + 10.0 * P / 2.0;
    assert_eq!(settle(&mut g, 11, t, 600), 0);
}

#[test]
fn without_a_rate_the_trimmed_mean_of_the_first_intervals_seeds_the_period() {
    let mut g = PictureGaps::new(None);
    let mut t = 1e9;
    g.note(1, t as u64);
    for i in 0..RING as u32 {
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
    assert_eq!(settle(&mut g, RING as u32 + 2, t + P, 100), 0);
    assert_eq!(PictureGaps::new(Some(0.0)).period_ns(), None);
}

#[test]
fn a_new_start_reads_no_interval_across_the_break() {
    let (mut g, s, t) = running();
    g.note(s, 0); // no timestamp
    feed(&mut g, &steady(s + 1, t + 5.0 * P, P, 3));
    g.note(s, (t + 9.0 * P) as u64); // a step back
    g.note(s + 1, (t + 9.0 * P) as u64); // a time that did not advance
    g.note(s + 2 + MAX_STEP, (t + 10.0 * P) as u64); // a jump past MAX_STEP
    assert_eq!(settle(&mut g, s + 3 + MAX_STEP, t + 11.0 * P, 100), 0);
    // a step of exactly MAX_STEP is an interval
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s + MAX_STEP - 1, t, P, 1));
    assert_eq!(settle(&mut g, s + MAX_STEP, t + P, 100), 0);
}

#[test]
fn a_confirmed_loss_still_counts_after_a_new_start() {
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s, t + 2.0 * P, P, 5)); // two missing, confirmed, held
    g.note(s, (t + 9.0 * P) as u64); // a step back before the hold ends
    assert_eq!(g.missing(), 2);
}

#[test]
fn a_pause_without_signal_counts_its_periods() {
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s, t + 60.0 * P, P, 5));
    assert_eq!(settle(&mut g, s + 5, t + 65.0 * P, 100), 60);
}

#[test]
fn a_wrong_negotiated_rate_is_corrected_by_the_source() {
    // rate detection failed: 30000/1001 negotiated, the source runs 60
    let mut g = PictureGaps::new(Some(1e9 * 1001.0 / 30000.0));
    feed(&mut g, &steady(1, 1e9, P, 300));
    assert_eq!(g.missing(), 0);
    assert!(
        (g.period_ns().unwrap() / P - 1.0).abs() < 0.01,
        "{:?}",
        g.period_ns()
    );
    feed(&mut g, &steady(301, 1e9 + 302.0 * P, P, 100));
    assert_eq!(g.missing(), 2);
}

#[test]
fn a_loss_counts_exactly_hold_frames_after_it_is_confirmed() {
    let (mut g, s, t) = running();
    // the first frame after one missing picture, then on time: confirmed on the third
    for i in 0..(CONFIRM as u32 - 1 + HOLD as u32) {
        g.note(s + i, (t + f64::from(i + 1) * P) as u64);
        assert_eq!(g.missing(), 0, "frame {i}");
    }
    let n = CONFIRM as u32 - 1 + HOLD as u32;
    g.note(s + n, (t + f64::from(n + 1) * P) as u64);
    assert_eq!(g.missing(), 1);
}

#[test]
fn two_losses_apart_count_two() {
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s, t + P, P, 100));
    feed(&mut g, &steady(s + 100, t + 102.0 * P, P, 100));
    assert_eq!(g.missing(), 2);
}

#[test]
fn after_a_sequence_jump_without_a_time_gap_a_loss_still_counts() {
    // the device skipped 2 numbers in one period (the level falls by 2), then one picture is lost
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s + 2, t, P, 20));
    feed(&mut g, &steady(s + 22, t + 21.0 * P, P, 100));
    assert_eq!(g.missing(), 1);
}

#[test]
fn outliers_never_steer_the_line_and_inliers_keep_it_on_the_source() {
    let (mut g, s, t) = running();
    let p0 = g.period_ns().unwrap();
    let late: Vec<(u32, f64)> = (0..600u32)
        .map(|i| {
            (
                s + i,
                t + f64::from(i) * P + if i % 2 == 0 { 0.45 } else { -0.45 } * P,
            )
        })
        .collect();
    feed(&mut g, &late);
    assert_eq!(
        g.period_ns().unwrap(),
        p0,
        "only outliers: the period never moved"
    );
    // inlier jitter of +-0.2 P keeps the period within 0.1 % and loses nothing
    let (mut g, s, t) = running();
    let wobble: Vec<(u32, f64)> = (0..3000u32)
        .map(|i| {
            (
                s + i,
                t + f64::from(i) * P + [0.2, -0.1, 0.15, -0.2, 0.05][i as usize % 5] * P,
            )
        })
        .collect();
    feed(&mut g, &wobble);
    assert_eq!(g.missing(), 0);
    assert!(
        (g.period_ns().unwrap() / P - 1.0).abs() < 1e-3,
        "{:?}",
        g.period_ns()
    );
}

#[test]
fn a_step_of_max_step_is_an_interval_and_one_past_it_a_new_start() {
    let (mut g, s, t) = running();
    let gap = f64::from(MAX_STEP) + 2.0;
    feed(
        &mut g,
        &steady(s + MAX_STEP - 1, t + (gap - 1.0) * P, P, 100),
    );
    assert_eq!(g.missing(), 2);
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s + MAX_STEP, t + gap * P, P, 100));
    assert_eq!(g.missing(), 0);
}

#[test]
fn an_on_time_frame_moves_the_line_an_eighth_of_its_offset() {
    let (mut g, s, t) = running();
    let before = g.line_ns;
    g.note(s, (t + 0.2 * P) as u64);
    let moved = g.line_ns - (before + P);
    assert!((moved / (0.2 * P) - PHASE_GAIN).abs() < 1e-3, "{moved}");
}

#[test]
fn a_burst_of_real_losses_is_no_rate_change() {
    // single pictures missing close together leave 2 P intervals among P ones: never a relock
    for (losses, every) in [(6u32, 5u32), (12, 2), (200, 3)] {
        let (mut g, s, t) = running();
        let mut frames = Vec::new();
        let (mut seq, mut slot) = (s, 0.0);
        for i in 0..losses * every {
            if i % every == 0 {
                slot += 1.0; // this slot's picture never came
            }
            frames.push((seq, t + slot * P));
            seq += 1;
            slot += 1.0;
        }
        feed(&mut g, &frames);
        assert_eq!(
            settle(&mut g, seq, t + slot * P, 100),
            u64::from(losses),
            "{losses}/{every}"
        );
    }
}

#[test]
fn frames_worked_off_back_to_back_after_a_stall_are_no_loss() {
    // the frames due at t, t+P, ... held up and delivered together, then on time again
    for (late, n) in [(1.5, 2u32), (2.5, 3), (3.5, 4)] {
        let (mut g, s, t) = running();
        let frames: Vec<(u32, f64)> = (0..n)
            .map(|i| (s + i, t + late * P + f64::from(i) * 1e5))
            .collect();
        feed(&mut g, &frames);
        assert_eq!(
            settle(&mut g, s + n, t + f64::from(n) * P, 100),
            0,
            "{late}"
        );
    }
    // delays decaying 0.9 / 0.7 / 0.55 / 0.3 P
    let (mut g, s, t) = running();
    let frames: Vec<(u32, f64)> = [0.9, 0.7, 0.55, 0.3]
        .iter()
        .enumerate()
        .map(|(i, d)| (s + i as u32, t + (i as f64 + d) * P))
        .collect();
    feed(&mut g, &frames);
    assert_eq!(settle(&mut g, s + 4, t + 4.0 * P, 100), 0);
}

#[test]
fn a_loss_inside_a_stall_worked_off_back_to_back_still_counts() {
    // slots t, t+P (lost), t+2P, t+3P: the three delivered ones come together at t+3.5P
    let (mut g, s, t) = running();
    let at = t + 3.5 * P;
    feed(&mut g, &[(s, at), (s + 1, at + 1e5), (s + 2, at + 2e5)]);
    assert_eq!(settle(&mut g, s + 3, t + 4.0 * P, 100), 1);
}

#[test]
fn a_fall_takes_back_only_the_newest_raises() {
    // a real loss, then (inside the hold) a stall whose frames come back to back: the stall's
    // raise goes, the loss stays
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s, t + P, P, 10));
    let late = t + 11.0 * P + 2.5 * P;
    feed(
        &mut g,
        &[(s + 10, late), (s + 11, late + 1e5), (s + 12, late + 2e5)],
    );
    assert_eq!(settle(&mut g, s + 13, t + 14.0 * P, 100), 1);
}
