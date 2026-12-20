use super::*;

fn at(t0: Instant, seconds: u64) -> Instant {
    t0 + Duration::from_secs(seconds)
}

#[test]
fn a_burst_passes_and_the_rest_is_counted() {
    let t0 = Instant::now();
    let mut b = LogBudget::new(t0);
    let got: Vec<_> = (0..9).map(|_| b.take(t0)).collect();
    assert_eq!(got[..6], [Some(0); 6]);
    assert_eq!(got[6..], [None; 3]);
    assert_eq!(b.take(at(t0, 9)), None, "not yet");
    assert_eq!(b.take(at(t0, 10)), Some(4), "one more, with what was lost");
    assert_eq!(b.take(at(t0, 10)), None);
    assert_eq!(b.take(at(t0, 20)), Some(1));
}

#[test]
fn a_quiet_time_gives_the_whole_burst_back_and_no_more() {
    let t0 = Instant::now();
    let mut b = LogBudget::new(t0);
    for _ in 0..6 {
        b.take(t0);
    }
    let passed = |b: &mut LogBudget, t| (0..20).filter(|_| b.take(t).is_some()).count();
    assert_eq!(passed(&mut b, at(t0, 30)), 3, "three steps");
    assert_eq!(passed(&mut b, at(t0, 30 + 86_400)), 6);
}

/// A connection storm of a minute: the lines stay countable.
#[test]
fn a_storm_gives_one_line_in_ten_seconds() {
    let t0 = Instant::now();
    let mut b = LogBudget::new(t0);
    let lines = (0..60_000)
        .filter(|ms| b.take(t0 + Duration::from_millis(*ms)).is_some())
        .count();
    assert_eq!(lines, 6 + 5);
}
