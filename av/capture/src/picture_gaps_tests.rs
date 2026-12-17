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
    assert_eq!(settle(&mut g, s + 5, t + 14.0 * P, 40), 9);
}

#[test]
fn late_frames_and_the_delays_behind_them_are_no_loss() {
    // (lateness of the frame due at t, of the one after it), in periods
    for (a, b) in [(1.0, 0.0), (0.6, 0.3), (0.55, 0.52), (0.7, 0.6), (0.9, 0.7)] {
        let (mut g, s, t) = running();
        feed(&mut g, &[(s, t + a * P), (s + 1, t + (1.0 + b) * P)]);
        assert_eq!(settle(&mut g, s + 2, t + 2.0 * P, 60), 0, "{a} {b}");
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
    assert_eq!(settle(&mut g, s + 3, t + 3.0 * P, 60), 0);
}

#[test]
fn an_early_frame_then_a_late_one_is_no_loss() {
    let (mut g, s, t) = running();
    feed(&mut g, &[(s, t - 0.6 * P), (s + 1, t + 1.6 * P)]);
    assert_eq!(settle(&mut g, s + 2, t + 2.0 * P, 60), 0);
}

#[test]
fn a_sequence_gap_is_not_counted_again() {
    // the device's own count of skipped frames is `capture_dropped`
    let (mut g, s, t) = running();
    assert_eq!(settle(&mut g, s + 2, t + 2.0 * P, 60), 0);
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
        feed(&mut g, &steady(s2, t2 + 3.0 * P * to, P * to, 60));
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
fn without_a_rate_the_median_of_the_first_intervals_seeds_the_period() {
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
    assert_eq!(settle(&mut g, RING as u32 + 2, t + P, 60), 0);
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
    assert_eq!(settle(&mut g, s + 3 + MAX_STEP, t + 11.0 * P, 60), 0);
    // a step of exactly MAX_STEP is an interval
    let (mut g, s, t) = running();
    feed(&mut g, &steady(s + MAX_STEP - 1, t, P, 1));
    assert_eq!(settle(&mut g, s + MAX_STEP, t + P, 60), 0);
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
    assert_eq!(settle(&mut g, s + 5, t + 65.0 * P, 40), 60);
}
