use super::*;

const PERIOD: Duration = Duration::from_nanos(16_666_340);
const RESERVE: Duration = Duration::from_millis(30);

fn key(k: &str) -> Arc<str> {
    k.into()
}

fn us(n: u64) -> Duration {
    Duration::from_micros(n)
}

/// The timecode of picture `n` at 60 a second, on a clock of its own.
fn code(n: u64) -> i64 {
    17_000_000_000_000_000 + (n * 10_000_000 / 60) as i64
}

#[test]
fn a_timecode_is_due_at_one_moment_for_every_screen() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let first = w.due(&key("A"), code(0), t, RESERVE);
    assert_eq!(first, t + RESERVE);
    // the other screen gets it 9 ms later, the third before the first got it
    assert_eq!(w.due(&key("B"), code(0), t + us(9_000), RESERVE), first);
    assert_eq!(w.due(&key("C"), code(0), t - us(4_000), RESERVE), first);
}

#[test]
fn a_late_arrival_moves_nothing_and_an_early_one_sets_the_step() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let at = |n: u64| t + Duration::from_nanos((code(n) - code(0)) as u64 * 100);
    w.due(&key("A"), code(0), at(0), RESERVE);
    assert_eq!(
        w.due(&key("A"), code(1), at(1) + us(12_000), RESERVE),
        at(1) + RESERVE
    );
    assert_eq!(
        w.due(&key("A"), code(2), at(2) - us(3_000), RESERVE),
        at(2) - us(3_000) + RESERVE
    );
    assert_eq!(
        w.due(&key("A"), code(3), at(3), RESERVE),
        at(3) - us(3_000) + RESERVE
    );
    // the early one counts for one window more, then is forgotten
    let kept = 2 + 60 * 9;
    for n in 4..=60 * 11 {
        let due = w.due(&key("A"), code(n), at(n), RESERVE);
        if n <= kept {
            assert_eq!(due, at(n) - us(3_000) + RESERVE, "picture {n}");
        }
    }
    assert_eq!(
        w.due(&key("A"), code(661), at(661), RESERVE),
        at(661) + RESERVE
    );
}

#[test]
fn another_sender_clock_starts_over() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(5);
    w.due(&key("A"), code(0), t, RESERVE);
    let later = t + us(16_667);
    assert_eq!(w.due(&key("A"), code(600), later, RESERVE), later + RESERVE);
    assert_eq!(
        w.due(&key("A"), code(0) + 1, later, RESERVE),
        later + RESERVE
    );
}

/// Three outputs 0, 1.8 and 2.7 ms apart; the pictures' clock runs `ppm` against theirs for
/// `secs`. Gives how many refreshes passed without a new picture, and how many pictures were
/// left out, on each output.
fn play(ppm: f64, secs: u64) -> Vec<(u64, u64)> {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let phases = [us(0), us(1_829), us(2_742)];
    let keys = ["A", "B", "C"].map(key);
    for (k, p) in keys.iter().zip(phases) {
        w.shown(k, 0, t + p, PERIOD);
    }
    // the refresh each output shows picture n in: the first whose flip can still be queued, which
    // took up to 2.5 ms on cam3
    let mut last: Option<u64> = None;
    let (mut repeats, mut lost) = (0, 0);
    for n in 0..secs * 60 {
        let ns = PERIOD.as_nanos() as f64 * n as f64 * (1.0 + ppm / 1e6);
        let at = t + Duration::from_nanos(ns as u64);
        let due = w.due(&key("A"), code(0) + (ns / 100.0) as i64, at, RESERVE);
        let shown = phases.map(|p| {
            let since = (due + us(3_900)).duration_since(t + p).as_nanos();
            (since / PERIOD.as_nanos() + 1) as u64
        });
        assert_eq!(shown[0], shown[1], "picture {n}");
        assert_eq!(shown[0], shown[2], "picture {n}");
        if let Some(l) = last {
            match shown[0] - l {
                0 => lost += 1,
                1 => {}
                more => repeats += more - 1,
            }
        }
        last = Some(shown[0]);
        // the outputs go on refreshing
        for (k, p) in keys.iter().zip(phases) {
            w.shown(k, n as i64, t + p + PERIOD * n as u32, PERIOD);
        }
    }
    vec![(repeats, lost)]
}

#[test]
fn a_picture_shows_in_the_same_refresh_on_every_output() {
    // 200 ppm: a whole period in 83 s, so two in 170 s
    assert_eq!(play(200.0, 170), [(2, 0)]);
    assert_eq!(play(-200.0, 170), [(0, 2)]);
}

#[test]
fn an_output_that_shows_a_picture_a_refresh_later_is_told() {
    let w = Wall::default();
    let t = Instant::now();
    assert!(!w.shown(&key("A"), 7, t, PERIOD));
    assert!(!w.shown(&key("B"), 7, t + us(2_742), PERIOD));
    assert!(w.shown(&key("C"), 7, t + us(2_742) + PERIOD, PERIOD));
    // the first one shown is what the others are held against, also when it came later
    assert!(!w.shown(&key("C"), 8, t + us(40_000), PERIOD));
    assert!(w.shown(&key("A"), 8, t + us(40_000) - PERIOD, PERIOD));
}

/// One output alone still keeps its flips clear of its own refresh; one that stopped no longer
/// counts, whatever its phase.
#[test]
fn an_output_that_stopped_is_left_out() {
    let w = Wall::default();
    let t = Instant::now();
    // 2.7 ms before B's phase: with A in the span a due time 5 ms before B's refresh moves
    w.shown(&key("A"), 1, t, PERIOD);
    w.shown(&key("B"), 1, t + us(2_742), PERIOD);
    // the reserve fits before it
    let refresh = t + us(2_742) + PERIOD * 3;
    // sent and received on one clock, `before` its refresh less the reserve
    let due = |before: u64, refresh: Instant| {
        let at = refresh - us(before) - RESERVE;
        let sent = Duration::from_secs(1) + at.duration_since(t);
        w.due(&key("A"), (sent.as_nanos() / 100) as i64, at, RESERVE)
    };
    let near = |a: Instant, b: Instant| {
        let off = a.max(b) - a.min(b);
        assert!(off < us(1), "{off:?} apart");
    };
    near(due(5_000, refresh), refresh + us(1_500));
    // 1.5 s later only B refreshes
    let last = t + us(2_742) + PERIOD * 90;
    w.shown(&key("B"), 2, last, PERIOD);
    let refresh = last + PERIOD * 3;
    // past the hysteresis' reach first, so the last move no longer counts
    near(due(9_000, refresh), refresh - us(9_000));
    near(due(5_000, refresh), refresh - us(5_000));
    near(due(3_900, refresh), refresh + us(1_500));
}

#[test]
fn a_silence_starts_the_step_over() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    w.due(&key("A"), code(0), t, RESERVE);
    // back after 6 s, 144 ms later against the sender's clock than before
    let at = t + Duration::from_secs(6) + us(144_000);
    assert_eq!(w.due(&key("A"), code(360), at, RESERVE), at + RESERVE);
}

#[test]
fn a_picture_without_a_timecode_has_only_its_arrival() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    for (n, none) in [0, -1, i64::MAX, i64::MIN, 0, i64::MAX].iter().enumerate() {
        let at = t + PERIOD * n as u32;
        assert_eq!(w.due(&key("A"), *none, at, RESERVE), at + RESERVE);
    }
    // a timecode that comes back seconds later is a new start
    w.due(&key("A"), code(1), t, RESERVE);
    let at = t + Duration::from_secs(3);
    assert_eq!(w.due(&key("A"), code(1), at, RESERVE), at + RESERVE);
}

#[test]
fn outputs_of_two_rates_say_so() {
    let w = Wall::default();
    let (a, b) = (key("A"), key("B"));
    let t = Instant::now();
    w.shown(&a, 1, t, PERIOD);
    w.shown(&b, 1, t, Duration::from_nanos(16_683_293));
    assert!(w.problem("A").unwrap().contains("another rate than B"));
    // 20 ppm apart is one rate
    w.shown(&b, 2, t, PERIOD + Duration::from_nanos(333));
    assert_eq!(w.problem("A"), None);
}

#[test]
fn a_screen_of_another_sender_is_told_after_two_seconds_and_keeps_its_own_time() {
    let w = Wall::default();
    let (a, b) = (key("A"), key("B"));
    let t = Instant::now() + Duration::from_secs(1);
    // B's sender runs 300 ms behind A's
    let sent = |n: u64| (code(n), code(n) + 7 - 3_000_000);
    for n in 0..120 {
        assert_eq!(w.problem("A"), None, "picture {n}");
        let at = t + PERIOD * n as u32;
        w.due(&a, sent(n).0, at, RESERVE);
        w.due(&b, sent(n).1, at, RESERVE);
    }
    for k in ["A", "B"] {
        assert!(w.problem(k).unwrap().contains("another sender"));
    }
    for n in 120..140 {
        let at = t + PERIOD * n as u32;
        for (k, c) in [(&a, sent(n).0), (&b, sent(n).1)] {
            let due = w.due(k, c, at, RESERVE);
            assert!(due > at + RESERVE - us(200) && due < at + RESERVE + us(200));
        }
    }
    // one common picture and both are in step
    let at = t + PERIOD * 140;
    assert_eq!(
        w.due(&a, code(140), at, RESERVE),
        w.due(&b, code(140), at, RESERVE)
    );
    assert_eq!((w.problem("A"), w.problem("B")), (None, None));
    // alone there is nobody to match
    let alone = Wall::default();
    for n in 0..200 {
        alone.due(&a, code(n), t + PERIOD * n as u32, RESERVE);
    }
    assert_eq!(alone.problem("A"), None);
}

/// 60 pictures a second on two 30 Hz outputs half a period apart show odd and even ones.
#[test]
fn screens_that_show_different_pictures_of_one_sender_have_one_sender() {
    let w = Wall::default();
    let (a, b) = (key("A"), key("B"));
    let t = Instant::now() + Duration::from_secs(1);
    for n in 0..200u64 {
        let at = t + PERIOD * n as u32;
        w.due(&a, code(n), at, RESERVE);
        w.due(&b, code(n), at, RESERVE);
        let by = if n % 2 == 0 { &a } else { &b };
        w.shown(by, code(n), at, PERIOD * 2);
    }
    assert!(w.problem("A").unwrap().contains("too far apart"));
}

#[test]
fn a_due_time_holds_a_while_and_the_older_pictures_too() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let first = w.due(&key("A"), code(0), t, RESERVE);
    for n in 1..=20 {
        // each one earlier against the sender's clock than the last
        w.due(
            &key("A"),
            code(n),
            t + PERIOD * n as u32 - us(200 * n),
            RESERVE,
        );
    }
    assert_eq!(w.due(&key("B"), code(0), t + us(90_000), RESERVE), first);
    // 100 ms after the first screen got it, it is another picture's
    let at = t + us(100_000);
    assert_eq!(w.due(&key("B"), code(0), at - us(1), RESERVE), first);
    assert_eq!(w.due(&key("B"), code(0), at, RESERVE), at + RESERVE);
}

#[test]
fn a_step_of_exactly_a_second_or_a_window_is_the_old_clock() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let sec = Duration::from_secs(1);
    w.due(&key("A"), code(0), t, RESERVE);
    assert_eq!(
        w.due(&key("A"), code(60), t + sec * 2, RESERVE),
        t + sec + RESERVE
    );

    // 5 s of silence are not yet a new start, and the first step counts to the end of the
    // window after its own
    let w = Wall::default();
    let late = us(10_000);
    let due = |after_us: u64, late: Duration| {
        let sent = code(0) + after_us as i64 * 10;
        w.due(&key("A"), sent, t + us(after_us) + late, RESERVE)
    };
    due(0, us(0));
    let old = |after_us: u64| t + us(after_us) + RESERVE;
    assert_eq!(due(4_990_000, late), old(4_990_000));
    assert_eq!(due(5_006_000, late), old(5_006_000));
    assert_eq!(due(9_998_000, late), old(9_998_000));
    assert_eq!(due(10_022_000, late), old(10_022_000) + late);
}

#[test]
fn only_another_output_s_showing_is_apart() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let (a, b) = (key("A"), key("B"));
    w.shown(&a, 7, t, PERIOD);
    assert!(!w.shown(&a, 7, t + PERIOD, PERIOD), "its own repeat");
    // a timecode that comes back a second later is another picture
    assert!(!w.shown(&b, 7, t + Duration::from_secs(1), PERIOD));
    assert!(!w.shown(&b, 7, t + Duration::from_secs(2), PERIOD));
    // more than half a period is another refresh
    let t = t + Duration::from_secs(2);
    assert!(!w.shown(&a, 7, t + PERIOD / 2, PERIOD));
    assert!(w.shown(&a, 7, t + PERIOD / 2 + us(1), PERIOD));
}

#[test]
fn an_output_that_stopped_a_second_ago_is_no_problem() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let sec = Duration::from_secs(1);
    let (a, b) = (key("A"), key("B"));
    w.shown(&b, 1, t, Duration::from_millis(20));
    for (after, told) in [(sec - us(1), true), (sec, false), (sec * 2, false)] {
        w.shown(&a, 1, t + after, PERIOD);
        assert_eq!(w.problem("A").is_some(), told, "{after:?}");
    }
}

/// The span around one output's refresh to the nanosecond, with a period of odd length. The card's
/// stamps of one output's refreshes lie up to 0.67 ms apart (cam3, 22.12.2026): due 0.5 ms after
/// one, a picture was taken as due before it and left out.
#[test]
fn a_due_time_moves_to_a_millisecond_and_a_half_after_the_refresh() {
    let period = Duration::from_nanos(16_666_341);
    let t = Instant::now() + Duration::from_secs(2);
    let w = Wall::default();
    // one that stopped exactly a second before is not counted
    w.shown(
        &key("A"),
        1,
        t - Duration::from_secs(1),
        Duration::from_millis(20),
    );
    w.shown(&key("B"), 1, t, period);
    let refresh = t + period * 3;
    let due = |w: &Wall, n: u64, at: Instant| w.due(&key("A"), n as i64, at - RESERVE, RESERVE);
    assert_eq!(due(&w, 1, refresh), refresh + us(1_500));
}

#[test]
fn a_due_time_at_the_span_s_end_is_clear_of_it() {
    let t = Instant::now() + Duration::from_secs(1);
    let w = Wall::default();
    w.shown(&key("A"), 1, t, PERIOD);
    let refresh = t + PERIOD * 3;
    // sent and received on one clock, due at the given moment
    let due = |at: Instant| {
        let at = at - RESERVE;
        w.due(
            &key("A"),
            at.duration_since(t).as_nanos() as i64 / 100,
            at,
            RESERVE,
        )
    };
    let near = |a: Instant, b: Instant| a.max(b) - a.min(b) < us(1);
    let end = refresh + us(1_500);
    assert_eq!(due(end), end);
    // not moved: the reach before the refresh is 4 ms, not 5
    let early = refresh + PERIOD - us(4_500);
    assert!(near(due(early), early));
}

#[test]
fn a_span_right_at_the_limit_still_has_a_common_moment() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let spread = PERIOD / 2 - us(2_000);
    w.shown(&key("A"), 1, t, PERIOD);
    w.shown(&key("B"), 1, t + spread, PERIOD);
    let refresh = t + PERIOD * 3;
    let due = w.due(&key("A"), 1, refresh - RESERVE, RESERVE);
    assert_eq!(due, refresh + spread + us(1_500));
}

#[test]
fn a_seat_tells_its_own_screen_s_problem() {
    let (_tx, config) = watch::channel(ScreenConfig::default());
    let seat = Seat {
        wall: Arc::default(),
        key: key("A"),
        config,
    };
    let t = Instant::now() + Duration::from_secs(1);
    seat.wall.shown(&seat.key, 1, t, PERIOD);
    assert_eq!(seat.problem(), None);
    seat.wall.shown(&key("B"), 1, t, Duration::from_millis(20));
    assert!(seat.problem().unwrap().contains("another rate than B"));
}

/// The sender's clock set back by half a second, less than a new clock's step: to timecodes it
/// has used already, or to others.
#[test]
fn a_smaller_step_back_is_followed_after_half_a_second() {
    let near = |a: Instant, b: Instant| a.max(b) - a.min(b) < us(200);
    for (back, used) in [(5_000_000, true), (5_000_007, false)] {
        let w = Wall::default();
        let (a, b) = (key("A"), key("B"));
        let t = Instant::now() + Duration::from_secs(1);
        let at = |n: u64| t + PERIOD * n as u32;
        for n in 0..60 {
            w.due(&a, code(n), at(n), RESERVE);
            w.due(&b, code(n), at(n), RESERVE);
        }
        for n in 60..200 {
            // the other screen asks first now
            let due = w.due(&b, code(n) - back, at(n), RESERVE);
            assert_eq!(w.due(&a, code(n) - back, at(n), RESERVE), due, "{n}");
            let ready = (used && n < 90) || n >= 92;
            if ready || n < 89 {
                assert_eq!(near(due, at(n) + RESERVE), ready, "picture {n}");
            }
        }
    }
}

#[test]
fn a_timecode_that_stands_still_has_only_its_arrival() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    for n in 0..200 {
        let at = t + PERIOD * n;
        assert_eq!(w.due(&key("A"), 77, at, RESERVE), at + RESERVE);
    }
}

#[test]
fn a_picture_without_a_timecode_keeps_clear_of_the_refreshes_too() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    w.shown(&key("A"), 1, t, PERIOD);
    w.shown(&key("B"), 1, t + us(1_829), PERIOD);
    let refresh = t + PERIOD * 3;
    let due = w.due(&key("A"), 0, refresh - us(500) - RESERVE, RESERVE);
    assert_eq!(due, refresh + us(1_829) + us(1_500));
}

/// vstack#130 review: a screen of another sender that paused came back into the others' step.
#[test]
fn a_screen_of_another_sender_stays_apart_after_a_pause() {
    let w = Wall::default();
    let (a, b, c) = (key("A"), key("B"), key("C"));
    let t = Instant::now() + Duration::from_secs(1);
    for n in 0..600u64 {
        let at = t + PERIOD * n as u32;
        let due = w.due(&a, code(n), at, RESERVE);
        assert_eq!(w.due(&b, code(n), at, RESERVE), due);
        // C's clock runs 300 ms ahead of theirs; it pauses for two seconds
        if !(300..420).contains(&n) {
            w.due(&c, code(n) + 3_000_007, at, RESERVE);
        }
        if n > 200 {
            assert!(due >= at + RESERVE - us(200), "picture {n}");
        }
    }
    assert!(w.problem("C").unwrap().contains("another sender"));
    assert_eq!(w.problem("A"), None);
}

/// The first picture is due before any output has shown one.
#[test]
fn a_wall_that_starts_has_a_common_moment_up_to_the_limit() {
    let t = Instant::now() + Duration::from_secs(1);
    // 60 Hz outputs 6.3 ms apart, and 120 Hz ones 1.8 ms
    for (spread, period) in [(us(6_300), PERIOD), (us(1_800), PERIOD / 2)] {
        let w = Wall::default();
        let (a, b) = (key("A"), key("B"));
        w.due(&a, code(0), t, RESERVE);
        w.due(&b, code(0), t, RESERVE);
        w.shown(&a, code(0), t, period);
        w.shown(&b, code(0), t + spread, period);
        w.due(&a, code(1), t + PERIOD, RESERVE);
        assert_eq!(w.problem("A"), None, "{spread:?}");
    }
}

/// Outputs right at the limit do not change their mind with every refresh.
#[test]
fn outputs_that_had_no_common_moment_must_come_closer_for_one() {
    let w = Wall::default();
    let (a, b) = (key("A"), key("B"));
    let t = Instant::now() + Duration::from_secs(1);
    let far = PERIOD / 2 - us(2_000);
    let refreshes = std::cell::Cell::new(0);
    // told after the refreshes of five seconds, which settle a phase
    let apart = |spread: Duration| {
        for _ in 0..300 {
            let at = t + PERIOD * refreshes.get();
            refreshes.set(refreshes.get() + 1);
            w.shown(&a, 1, at, PERIOD);
            w.shown(&b, 1, at + spread, PERIOD);
            w.due(&a, 0, at, RESERVE);
        }
        w.problem("A").is_some_and(|p| p.contains("too far apart"))
    };
    assert!(!apart(far - us(1)));
    assert!(apart(far + us(2)));
    assert!(apart(far - us(1)));
    assert!(apart(far - us(298)));
    assert!(!apart(far - us(302)));
    assert!(!apart(far - us(1)));
}

#[test]
fn pictures_late_now_and_then_are_no_step() {
    let w = Wall::default();
    let a = key("A");
    let t = Instant::now() + Duration::from_secs(1);
    let at = |n: u64| t + PERIOD * n as u32;
    for n in 0..200 {
        // 50 ms late for 0.4 s, then one in time
        let late = if n % 25 == 0 { us(0) } else { us(50_000) };
        let due = w.due(&a, code(n), at(n) + late, RESERVE);
        assert!(due < at(n) + RESERVE + us(200), "picture {n}");
    }
}

/// vstack#130 review: two outputs half a period apart, or of two rates, and each picture was due
/// just before one's refresh: that one missed every second picture.
#[test]
fn without_a_common_moment_each_output_keeps_clear_of_its_own_refresh() {
    for (phase, period, why) in [
        (PERIOD / 2, PERIOD, "too far apart"),
        (us(3_000), Duration::from_millis(20), "another rate than A"),
    ] {
        let w = Wall::default();
        let (a, b) = (key("A"), key("B"));
        let t = Instant::now() + Duration::from_secs(1);
        w.shown(&a, 1, t, PERIOD);
        w.shown(&b, 1, t + phase, period);
        assert!(w.problem("B").unwrap().contains(why));
        for (k, refresh) in [(&a, t + PERIOD * 3), (&b, t + phase + period * 3)] {
            let w = &w;
            let at = |before: Duration| refresh - before - RESERVE;
            // no timecode: due by its arrival alone
            assert_eq!(w.due(k, 0, at(us(500)), RESERVE), refresh + us(1_500));
            assert_eq!(w.due(k, 0, at(us(9_000)), RESERVE), refresh - us(9_000));
        }
    }
}

#[test]
fn pictures_without_a_timecode_are_not_compared_and_said() {
    let w = Wall::default();
    let (a, b) = (key("A"), key("B"));
    let t = Instant::now() + Duration::from_secs(1);
    for (n, none) in [0, i64::MAX, 0].into_iter().enumerate() {
        let at = t + PERIOD * n as u32;
        w.due(&a, none, at, RESERVE);
        assert_eq!(
            w.problem("A").is_some(),
            n > 0,
            "alone there is nothing to align"
        );
        w.due(&b, none, at, RESERVE);
        assert!(!w.shown(&a, none, at, PERIOD));
        assert!(!w.shown(&b, none, at + PERIOD, PERIOD));
    }
    assert!(w.problem("B").unwrap().contains("no timecode"));
    // a timecode seen again after a second counts anew
    w.shown(&a, 9, t, PERIOD);
    let later = t + Duration::from_secs(2);
    assert!(!w.shown(&b, 9, later, PERIOD));
    assert!(w.shown(&a, 9, later + PERIOD, PERIOD));
}

/// At 120 Hz the moments kept clear take most of a period: what is left must still be one.
#[test]
fn a_fast_output_s_span_leaves_a_part_of_the_period() {
    let period = PERIOD / 2;
    let t = Instant::now() + Duration::from_secs(1);
    let apart = |spread: Duration| {
        let w = Wall::default();
        w.shown(&key("A"), 1, t, period);
        w.shown(&key("B"), 1, t + spread, period);
        w.problem("A").is_some()
    };
    let far = period - us(6_500);
    assert!(!apart(far));
    assert!(apart(far + us(1)));
}

#[test]
fn pictures_exactly_a_step_late_are_late_and_a_little_more_is_a_step() {
    for (late, moved) in [(us(20_000), us(0)), (us(20_001), us(20_001))] {
        let w = Wall::default();
        let t = Instant::now() + Duration::from_secs(1);
        let due = |ms: u64, late: Duration| {
            let at = t + Duration::from_millis(ms);
            let due = w.due(&key("A"), code(0) + ms as i64 * 10_000, at + late, RESERVE);
            due.duration_since(at)
        };
        assert_eq!(due(0, us(0)), RESERVE);
        for ms in (10..500).step_by(10) {
            assert_eq!(due(ms, late), RESERVE, "{ms} ms");
        }
        assert_eq!(due(600, late), RESERVE + moved);
    }
}

/// A timecode that stands still says nothing of its sender: no other screen's pictures are missed.
#[test]
fn a_timecode_that_stands_still_makes_no_other_sender() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    for n in 0..300 {
        let at = t + PERIOD * n;
        w.due(&key("A"), code(0), at, RESERVE);
        w.due(&key("B"), 0, at, RESERVE);
    }
    assert_eq!(w.problem("A"), None);
}

/// An output without a mode has no period.
#[test]
fn an_output_without_a_period_moves_nothing() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    for n in 0..2 {
        w.shown(&key("A"), 1, t + PERIOD * n, Duration::ZERO);
        assert_eq!(w.due(&key("A"), 0, t, RESERVE), t + RESERVE);
    }
}

#[test]
fn a_screen_whose_pictures_stopped_a_second_ago_is_no_company() {
    let t = Instant::now() + Duration::from_secs(3);
    let sec = Duration::from_secs(1);
    for (after, told) in [(sec - us(1), true), (sec, false), (sec * 2, false)] {
        let w = Wall::default();
        w.due(&key("B"), 0, t, RESERVE);
        w.due(&key("A"), 0, t + after, RESERVE);
        assert_eq!(w.problem("A").is_some(), told, "{after:?}");
    }
}

/// Pictures lost by the refreshes, pictures apart, and how often the wall said it is split, over
/// 60 s of two outputs `spread` apart whose stamps lie up to 0.67 ms late.
fn wobble(period: Duration, spread: Duration) -> usize {
    let w = Wall::default();
    let (a, b) = (key("A"), key("B"));
    let t = Instant::now() + Duration::from_secs(1);
    let mut seed = 7u64;
    let mut late = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        us((seed >> 33) % 670)
    };
    let mut split = 0;
    for n in 0..6_000u32 {
        let at = t + period * n;
        w.shown(&a, 0, at + late(), period);
        w.shown(&b, 0, at + spread + late(), period);
        w.due(&a, 0, at, RESERVE);
        split += usize::from(w.problem("A").is_some());
    }
    split
}

/// vstack#130 review: the card's stamps of one output's refreshes wobble, and outputs near the
/// limit changed between one moment and one each, losing pictures every time.
#[test]
fn stamps_that_wobble_do_not_split_the_wall() {
    // nearer to the limit than one stamp's wobble
    assert_eq!(wobble(PERIOD, us(5_900)), 0);
    assert_eq!(wobble(PERIOD / 2, us(1_400)), 0);
    // 144 Hz, in step
    assert_eq!(wobble(Duration::from_nanos(6_944_444), us(0)), 0);
    // and past the limit it stays split
    assert_eq!(wobble(PERIOD, us(6_800)), 6_000);
}

/// An output that starts anew has a new phase, and that one counts at once.
#[test]
fn a_new_phase_counts_at_once() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    for n in 0..100 {
        w.shown(&key("A"), 1, t + PERIOD * n, PERIOD);
    }
    let moved = t + PERIOD * 100 + us(3_000);
    w.shown(&key("A"), 1, moved, PERIOD);
    let refresh = moved + PERIOD * 3;
    let due = w.due(&key("A"), 0, refresh - RESERVE, RESERVE);
    assert_eq!(due, refresh + us(1_500));
}

#[test]
fn outputs_too_fast_for_a_common_moment_say_so() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    for k in ["A", "B"] {
        w.shown(&key(k), 1, t, Duration::from_nanos(4_166_667));
    }
    assert!(w.problem("A").unwrap().contains("too fast"));
}

/// Another mode: its first refresh is the phase, though it comes where the old one's would.
#[test]
fn a_new_period_starts_the_phase_over() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    w.shown(&key("A"), 1, t, PERIOD);
    let period = Duration::from_millis(20);
    let at = t + period + us(500);
    w.shown(&key("A"), 1, at, period);
    let refresh = at + period * 2;
    let due = w.due(&key("A"), 0, refresh - RESERVE, RESERVE);
    assert_eq!(due, refresh + us(1_500));
}

/// A stamp early or late moves the phase by its 32nd part, to the nanosecond; after a second of
/// silence it is the phase.
#[test]
fn a_stamp_moves_the_phase_by_a_part_of_its_distance() {
    let period = Duration::from_nanos(16_666_341);
    let t = Instant::now() + Duration::from_secs(2);
    let end = |n: u32, early: Duration, late: Duration| {
        let w = Wall::default();
        w.shown(&key("A"), 1, t, period);
        w.shown(&key("A"), 1, t + period * n - early + late, period);
        let refresh = t + period * (n + 2);
        let due = w.due(&key("A"), 0, refresh - RESERVE, RESERVE);
        (due - us(1_500), refresh)
    };
    let (got, refresh) = end(1, us(0), us(0));
    assert_eq!(got, refresh);
    let (got, refresh) = end(1, us(640), us(0));
    assert_eq!(got, refresh - us(20));
    let (got, refresh) = end(1, us(0), us(640));
    assert_eq!(got, refresh + us(20));
    let (got, refresh) = end(61, us(0), us(640));
    assert_eq!(got, refresh + us(640));
}

/// One output that refreshed at `t`, and pictures that each arrive [`RESERVE`] before they are due.
struct One {
    w: Wall,
    t: Instant,
}

impl One {
    fn new() -> Self {
        let (w, t) = (Wall::default(), Instant::now() + Duration::from_secs(5));
        w.shown(&key("A"), 0, t, PERIOD);
        // the step of the clocks
        w.place(&key("Z"), code(0), t, RESERVE);
        Self { w, t }
    }

    /// The picture for refresh `n` (after the one at `t`), `off` us after the earliest moment of
    /// it: the refresh screen `k` shows it in, `None` when it is left out.
    fn put(&self, k: &str, n: u64, off: u64) -> (Option<u64>, Fate) {
        // refresh n is for due times from 1.5 ms after the one before to 4 ms before it
        let due = PERIOD * (n as u32 - 1) + us(1_600 + off);
        let at = self.t + due - RESERVE;
        let stamp = code(0) + (at - self.t).as_nanos() as i64 / 100;
        // the outputs go on refreshing
        self.w
            .shown(&key("A"), 0, self.t + PERIOD * (n as u32 - 3), PERIOD);
        let (due, fate, _) = self.w.place(&key(k), stamp, at, RESERVE);
        let since = (due - self.t).as_nanos() - 1_500_000;
        let shown = (since / PERIOD.as_nanos() + 1) as u64;
        ((fate != Fate::LeftOut).then_some(shown), fate)
    }
}

use Fate::{Later, LeftOut, Own};

#[test]
fn the_second_picture_of_a_refresh_takes_the_next_while_the_sender_leaves_some_free() {
    let o = One::new();
    assert_eq!(o.put("A", 10, 0), (Some(10), Own));
    // no refresh was free so far: the sender may fill them all
    assert_eq!(o.put("A", 10, 9_000), (None, LeftOut));
    assert_eq!(o.put("A", 11, 0), (Some(11), Own));
    // 12 stays free
    assert_eq!(o.put("A", 13, 0), (Some(13), Own));
    assert_eq!(o.put("A", 13, 9_000), (Some(14), Later));
    // the ones after it each find theirs taken, until one is free
    assert_eq!(o.put("A", 14, 0), (Some(15), Later));
    assert_eq!(o.put("A", 15, 0), (Some(16), Later));
    // never two refreshes later
    assert_eq!(o.put("A", 15, 9_000), (None, LeftOut));
    assert_eq!(o.put("A", 16, 0), (Some(17), Later));
    assert_eq!(o.put("A", 18, 0), (Some(18), Own));
    assert_eq!(o.put("A", 19, 0), (Some(19), Own));
}

#[test]
fn a_sender_that_left_no_refresh_free_for_a_second_loses_the_second_picture() {
    // 60 pictures after the free refresh are due just within a second of it
    for (n, shown) in [(71, Some(72)), (72, None)] {
        let o = One::new();
        o.put("A", 10, 0);
        for n in 12..=n {
            assert_eq!(o.put("A", n, 0), (Some(n), Own));
        }
        assert_eq!(o.put("A", n, 9_000).0, shown, "{n}");
    }
}

#[test]
fn a_picture_shown_later_comes_back_to_its_time_when_no_refresh_was_free_for_a_second() {
    let o = One::new();
    o.put("A", 10, 0);
    o.put("A", 12, 0);
    o.put("A", 12, 9_000);
    let fates: Vec<Fate> = (13..80).map(|n| o.put("A", n, 0).1).collect();
    let out = fates.iter().position(|f| *f == LeftOut).unwrap();
    assert_eq!(out, 73 - 13);
    assert!(fates[..out].iter().all(|f| *f == Later));
    assert!(fates[out + 1..].iter().all(|f| *f == Own));
    // coming back left none free
    assert_eq!(o.put("A", 79, 9_000), (None, LeftOut));
}

#[test]
fn every_screen_shows_a_moved_picture_in_the_same_refresh_and_has_its_own_line() {
    let o = One::new();
    for k in ["A", "B"] {
        o.put(k, 10, 0);
        o.put(k, 12, 0);
    }
    // B asks first
    assert_eq!(o.put("B", 12, 9_000), (Some(13), Later));
    assert_eq!(o.put("A", 12, 9_000), (Some(13), Later));
    assert_eq!(o.put("B", 13, 0), (Some(14), Later));
    assert_eq!(o.put("A", 13, 0), (Some(14), Later));
    // another screen's picture takes no refresh of this one
    assert_eq!(o.put("B", 20, 0), (Some(20), Own));
    assert_eq!(o.put("A", 20, 5_000), (Some(20), Own));
    // what the first screen was told to leave out, the others leave out
    assert_eq!(o.put("A", 20, 6_000), (Some(21), Later));
    assert_eq!(o.put("A", 20, 7_000), (None, LeftOut));
    assert_eq!(o.put("B", 20, 7_000), (None, LeftOut));
}

#[test]
fn a_picture_out_of_turn_moves_nothing() {
    let o = One::new();
    o.put("A", 10, 0);
    o.put("A", 12, 1_000);
    assert_eq!(o.put("A", 12, 0), (Some(12), Own));
    // the next one still finds 12 taken
    assert_eq!(o.put("A", 12, 9_000), (Some(13), Later));
}

#[test]
fn the_pictures_no_other_screen_got_are_counted() {
    let o = One::new();
    for n in 10..100 {
        o.put("A", n, 0);
        if n % 10 != 0 {
            o.put("B", n, 0);
        }
    }
    // the first of Z and 26 of these 90 are forgotten, 10 and 20 and 30 of A alone
    assert_eq!(o.w.alone("Z"), 1);
    assert_eq!(o.w.alone("A"), 3);
    assert_eq!(o.w.alone("B"), 0);
    assert_eq!(o.w.alone("C"), 0);
}

#[test]
fn a_seat_counts_what_became_of_its_pictures() {
    let o = One::new();
    let (_tx, config) = watch::channel(ScreenConfig::default());
    let t = o.t;
    let seat = Seat {
        wall: Arc::new(o.w),
        key: key("A"),
        config,
    };
    let c = Counters::default();
    let due = |n: u32, off: u64| {
        let at = t + PERIOD * (n - 1) + us(1_600 + off) - RESERVE;
        let stamp = code(0) + (at - t).as_nanos() as i64 / 100;
        seat.due(stamp, at, RESERVE, &c).is_some()
    };
    let shown = [(10, 0), (12, 0), (12, 5_000), (12, 9_000)].map(|(n, off)| due(n, off));
    assert_eq!(shown, [true, true, true, false]);
    assert_eq!(c.wall_later.load(Ordering::Relaxed), 1);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 1);
    for n in 13..90 {
        due(n, 0);
    }
    assert!(c.wall_alone.load(Ordering::Relaxed) > 0);
}

/// The outputs refresh 6 ms apart, just near enough: the refresh a picture is due for is told
/// by the last one, where no picture is due.
#[test]
fn outputs_far_apart_still_tell_whose_refresh_is_taken() {
    let o = One::new();
    o.w.shown(&key("B"), 0, o.t + us(6_000), PERIOD);
    let put = |after: Duration| {
        let at = o.t + PERIOD * 5 + after - RESERVE;
        let stamp = code(0) + (at - o.t).as_nanos() as i64 / 100;
        o.w.place(&key("A"), stamp, at, RESERVE).1
    };
    // the first and the last moment a picture for one refresh may be due at
    assert_eq!(put(us(7_600)), Own);
    assert_eq!(put(PERIOD - us(5_100)), LeftOut);
    assert_eq!(put(PERIOD + us(7_600)), Own);
}

#[test]
fn a_free_refresh_counts_for_exactly_a_second() {
    for (early, fate) in [(1, Later), (0, LeftOut)] {
        let o = One::new();
        o.put("A", 10, 0);
        for n in 12..=72 {
            o.put("A", n, 0);
        }
        let freed = o.t + PERIOD * 11 + us(1_600) - RESERVE;
        let at = freed + Duration::from_secs(1) - Duration::from_nanos(early);
        let stamp = code(0) + (at - o.t).as_nanos() as i64 / 100;
        assert_eq!(o.w.place(&key("A"), stamp, at, RESERVE).1, fate, "{early}");
    }
}

#[test]
fn a_timecode_long_forgotten_is_no_second_picture_of_its_refresh() {
    let o = One::new();
    o.put("A", 10, 0);
    // another screen's pictures push it out
    for n in 0..REMEMBERED as u64 {
        o.put("B", 11, n * 10);
    }
    assert_eq!(o.put("A", 10, 0), (Some(10), Own));
}

#[test]
fn the_free_refresh_that_brings_a_late_picture_back_counts_as_one() {
    let o = One::new();
    o.put("A", 10, 0);
    o.put("A", 12, 0);
    o.put("A", 12, 9_000);
    for n in 13..=60 {
        assert_eq!(o.put("A", n, 0).1, Later);
    }
    for n in 62..=100 {
        assert_eq!(o.put("A", n, 0).1, Own);
    }
    assert_eq!(o.put("A", 100, 9_000), (Some(101), Later));
}

#[test]
fn a_sender_clock_set_back_by_a_second_starts_the_refreshes_over() {
    for (back, fate) in [(1_000_000, LeftOut), (999_999, Own)] {
        let o = One::new();
        let put = |at: Instant| {
            let stamp = code(0) + (at - o.t).as_nanos() as i64 / 100;
            o.w.place(&key("A"), stamp, at, RESERVE).1
        };
        let last = o.t + PERIOD * 80;
        put(last);
        // two pictures for one refresh, as if a second ago
        let due = last - us(back);
        assert_eq!(put(due), Own);
        assert_eq!(put(due + us(500)), fate, "{back}");
    }
}

/// The picture `ms` after the first, as the sender stamped it on one output.
fn handed(ms: f64) -> i64 {
    code(0) + (ms * 10_000.0) as i64
}

/// What each output's picture is due by: the stamp of the screen that asked first.
#[test]
fn a_picture_stamped_a_little_later_on_another_output_is_the_same_one() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let put = |k: &str, ms: f64, came: u64| w.place(&key(k), handed(ms), t + us(came), RESERVE);
    let first = put("A", 0.0, 0);
    assert_eq!(first.2, handed(0.0));
    assert_eq!(put("B", 1.8, 2_000), first);
    assert_eq!(put("C", 7.9, 8_000), first);
    // the next one: screen C has it first
    let next = put("C", 21.0, 21_000);
    assert_eq!(next.2, handed(21.0));
    assert_eq!(put("A", 16.7, 21_500), next);
    assert_eq!(put("B", 17.5, 22_000), next);
    // 8 ms and more after it is another picture
    assert_eq!(put("A", 33.0, 33_000).2, handed(33.0));
    assert_eq!(put("B", 41.0, 41_000).2, handed(41.0));
    assert!(!w.shown(&key("A"), first.2, t, PERIOD));
    assert!(w.shown(&key("B"), first.2, t + PERIOD, PERIOD));
}

/// Two pictures sent close after each other: every output has them in the same order.
#[test]
fn the_first_picture_the_screen_has_not_had_is_the_same_one() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let put = |k: &str, ms: f64| w.place(&key(k), handed(ms), t + us(20_000), RESERVE).2;
    assert_eq!(put("A", 0.0), handed(0.0));
    assert_eq!(put("A", 6.0), handed(6.0));
    assert_eq!(put("B", 3.6), handed(0.0));
    assert_eq!(put("B", 9.6), handed(6.0));
    // B has had both: a picture of its own
    assert_eq!(put("B", 10.0), handed(10.0));
    // the same stamp is the same picture, also when an older one waits
    assert_eq!(put("C", 6.0), handed(6.0));
}

/// Two machines whose clocks lie so far apart that the one's pictures would be due before they
/// came if they went by the other's.
#[test]
fn another_sender_s_picture_that_comes_after_the_reserve_is_not_the_same_one() {
    for behind in [3u64, 31, 50, 80, 95] {
        let w = Wall::default();
        let t = Instant::now() + Duration::from_secs(1);
        let mut early = 0;
        for n in 0..600u64 {
            let at = t + Duration::from_nanos((code(n) - code(0)) as u64 * 100);
            w.due(&key("A"), code(n), at, RESERVE);
            let due = w.due(&key("B"), code(n) + 7 - behind as i64 * 10_000, at, RESERVE);
            early += u32::from(n >= 300 && due < at);
        }
        assert_eq!(early, 0, "{behind} ms behind");
        let told = w.problem("B").is_some_and(|p| p.contains("another sender"));
        assert_eq!(told, behind > 30, "{behind} ms behind");
    }
}

/// The way back out of the span to the nanosecond: 4.8 ms where the outputs' refreshes leave it,
/// less where they lie further apart, so that a part of the period stays clear, and never under
/// 1 ms.
#[test]
fn the_way_back_out_of_the_span_leaves_a_part_of_the_period() {
    let period = 16_666_667;
    for (first, last, reach) in [
        (0, 0, 4_800_000),
        // 16.666667 less the span of 12.5 ms and the 1 ms that stays
        (-1_000_000, 6_000_000, 3_166_667),
        (-1_000_000, 9_000_000, 1_000_000),
    ] {
        let from = 5 * period;
        let span = Span {
            from,
            period,
            first,
            last,
        };
        let start = from + first - BEFORE_NS;
        let out = |due: i64| {
            let mut moved = true;
            let to = span.clear(due, &mut moved);
            assert_eq!(moved, to != due);
            to
        };
        assert_eq!(out(start - reach), from + last + AFTER_NS, "{reach}");
        assert_eq!(out(start - reach - 1), start - reach - 1, "{reach}");
    }
}
