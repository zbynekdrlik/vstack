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
    let first = w.due(code(0), t, RESERVE);
    assert_eq!(first, t + RESERVE);
    // the other screen gets it 9 ms later, the third before the first got it
    assert_eq!(w.due(code(0), t + us(9_000), RESERVE), first);
    assert_eq!(w.due(code(0), t - us(4_000), RESERVE), first);
}

#[test]
fn a_late_arrival_moves_nothing_and_an_early_one_sets_the_step() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    let at = |n: u64| t + Duration::from_nanos((code(n) - code(0)) as u64 * 100);
    w.due(code(0), at(0), RESERVE);
    assert_eq!(w.due(code(1), at(1) + us(12_000), RESERVE), at(1) + RESERVE);
    assert_eq!(
        w.due(code(2), at(2) - us(3_000), RESERVE),
        at(2) - us(3_000) + RESERVE
    );
    assert_eq!(w.due(code(3), at(3), RESERVE), at(3) - us(3_000) + RESERVE);
    // the early one counts for one window more, then is forgotten
    let kept = 2 + 60 * 9;
    for n in 4..=60 * 11 {
        let due = w.due(code(n), at(n), RESERVE);
        if n <= kept {
            assert_eq!(due, at(n) - us(3_000) + RESERVE, "picture {n}");
        }
    }
    assert_eq!(w.due(code(661), at(661), RESERVE), at(661) + RESERVE);
}

#[test]
fn another_sender_clock_starts_over() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(5);
    w.due(code(0), t, RESERVE);
    let later = t + us(16_667);
    assert_eq!(w.due(code(600), later, RESERVE), later + RESERVE);
    assert_eq!(w.due(code(0) + 1, later, RESERVE), later + RESERVE);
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
    // the refresh each output shows picture n in: the first whose flip can still be queued
    let mut last: Option<u64> = None;
    let (mut repeats, mut lost) = (0, 0);
    for n in 0..secs * 60 {
        let ns = PERIOD.as_nanos() as f64 * n as f64 * (1.0 + ppm / 1e6);
        let at = t + Duration::from_nanos(ns as u64);
        let due = w.due(code(0) + (ns / 100.0) as i64, at, RESERVE);
        let shown = phases.map(|p| {
            let since = (due + us(1_000)).duration_since(t + p).as_nanos();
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

/// Outputs half a period apart leave no moment clear of all: the due time stays.
#[test]
fn outputs_spread_over_the_period_move_nothing() {
    let w = Wall::default();
    let t = Instant::now();
    w.shown(&key("A"), 1, t, PERIOD);
    w.shown(&key("B"), 1, t + PERIOD / 2, PERIOD);
    for n in 0..16 {
        let at = t + us(1_000 * n);
        assert_eq!(w.due(n as i64 * 10_000, at, RESERVE), at + RESERVE);
    }
}

/// One output alone still keeps its flips clear of its own refresh; one that stopped no longer
/// counts, whatever its phase.
#[test]
fn an_output_that_stopped_is_left_out() {
    let w = Wall::default();
    let t = Instant::now();
    // 2.7 ms before B's phase: with A in the span a due time 3 ms before B's refresh moves
    w.shown(&key("A"), 1, t, PERIOD);
    w.shown(&key("B"), 1, t + us(2_742), PERIOD);
    // the reserve fits before it
    let refresh = t + us(2_742) + PERIOD * 3;
    // sent and received on one clock, `before` its refresh less the reserve
    let due = |before: u64, refresh: Instant| {
        let at = refresh - us(before) - RESERVE;
        let sent = Duration::from_secs(1) + at.duration_since(t);
        w.due((sent.as_nanos() / 100) as i64, at, RESERVE)
    };
    let near = |a: Instant, b: Instant| {
        let off = a.max(b) - a.min(b);
        assert!(off < us(1), "{off:?} apart");
    };
    near(due(3_000, refresh), refresh + us(500));
    // 1.5 s later only B refreshes
    let last = t + us(2_742) + PERIOD * 90;
    w.shown(&key("B"), 2, last, PERIOD);
    let refresh = last + PERIOD * 3;
    // past the hysteresis' reach first, so the last move no longer counts
    near(due(8_000, refresh), refresh - us(8_000));
    near(due(3_000, refresh), refresh - us(3_000));
    near(due(1_900, refresh), refresh + us(500));
}

#[test]
fn a_silence_starts_the_step_over() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    w.due(code(0), t, RESERVE);
    // back after 6 s, 144 ms later against the sender's clock than before
    let at = t + Duration::from_secs(6) + us(144_000);
    assert_eq!(w.due(code(360), at, RESERVE), at + RESERVE);
}

#[test]
fn a_picture_without_a_timecode_has_only_its_arrival() {
    let w = Wall::default();
    let t = Instant::now() + Duration::from_secs(1);
    for (n, none) in [0, -1, i64::MAX, i64::MIN, 0, i64::MAX].iter().enumerate() {
        let at = t + PERIOD * n as u32;
        assert_eq!(w.due(*none, at, RESERVE), at + RESERVE);
    }
    // one that stands still is none either
    w.due(code(1), t, RESERVE);
    let at = t + Duration::from_secs(3);
    assert_eq!(w.due(code(1), at, RESERVE), at + RESERVE);
}

#[test]
fn outputs_of_two_rates_move_nothing_and_say_so() {
    let w = Wall::default();
    let (a, b) = (key("A"), key("B"));
    let t = Instant::now();
    w.shown(&a, 1, t, PERIOD);
    w.shown(&b, 1, t, Duration::from_nanos(16_683_293));
    for n in 0..16 {
        let at = t + us(1_000 * n);
        assert_eq!(w.due(1 + n as i64 * 10_000, at, RESERVE), at + RESERVE);
    }
    assert!(w.problem("A").unwrap().contains("another rate than B"));
    // 20 ppm apart is one rate
    w.shown(&b, 2, t, PERIOD + Duration::from_nanos(333));
    assert_eq!(w.problem("A"), None);
}

#[test]
fn a_screen_of_another_sender_is_told_after_two_seconds() {
    let w = Wall::default();
    let (a, b) = (key("A"), key("B"));
    let t = Instant::now();
    for n in 1..=120 {
        assert_eq!(w.problem("A"), None, "picture {n}");
        let at = t + PERIOD * n as u32;
        w.shown(&a, n, at, PERIOD);
        w.shown(&b, 500_000 + n, at, PERIOD);
    }
    assert!(w.problem("A").unwrap().contains("another sender"));
    // one common picture and both are in step
    w.shown(&a, 121, t + PERIOD * 121, PERIOD);
    w.shown(&b, 121, t + PERIOD * 121, PERIOD);
    assert_eq!((w.problem("A"), w.problem("B")), (None, None));
    // alone there is nobody to match
    let alone = Wall::default();
    for n in 1..=200 {
        alone.shown(&a, n, t + PERIOD * n as u32, PERIOD);
    }
    assert_eq!(alone.problem("A"), None);
}
