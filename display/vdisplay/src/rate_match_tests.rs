use super::*;

const RATE: u32 = 48_000;

/// `frames` stereo frames of a 1 kHz tone from frame `from`, the right channel inverted.
fn tone(from: usize, frames: usize) -> Vec<f32> {
    (from..from + frames)
        .flat_map(|n| {
            let s = (n as f32 * 1000.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.5;
            [s, -s]
        })
        .collect()
}

fn converted(m: &mut RateMatch, samples: &[f32]) -> Vec<f32> {
    m.convert(samples, true).unwrap().expect("it plays")
}

#[test]
fn the_sound_passes_untouched_until_it_plays() {
    let mut m = RateMatch::new(RATE, 2);
    assert!(m.fits(RATE, 2) && !m.fits(44_100, 2) && !m.fits(RATE, 1));
    let s = tone(0, 1601);
    assert_eq!(m.convert(&s, false).unwrap(), None);
    m.observe(0.1).unwrap();
    assert_eq!(m.applied_ppm(), 0.0);
}

#[test]
fn the_converter_takes_over_without_a_gap_or_a_repeat() {
    // every length of the passed sound: less than the history, and more
    for passed in [0, 10, HISTORY, 1601] {
        let mut m = RateMatch::new(RATE, 2);
        let mut out = tone(0, passed);
        assert_eq!(m.convert(&out, false).unwrap(), None);
        for n in 0..5 {
            out.extend(converted(&mut m, &tone(passed + n * 1601, 1601)));
        }
        let whole = tone(0, out.len() / 2);
        let from = if passed == 0 { 2 * TAPS } else { 0 };
        for (i, (got, want)) in out.iter().zip(&whole).enumerate().skip(from) {
            assert!(
                (got - want).abs() < 2e-3,
                "sample {i} after {passed} passed frames: {got}, not {want}"
            );
        }
        // all but the filter's delay and a rest under one block came out
        let missing = passed + 5 * 1601 - out.len() / 2;
        assert!(
            (TAPS / 2 - 1..TAPS / 2 + BLOCK + 1).contains(&missing),
            "{missing}"
        );
    }
}

#[test]
fn a_stopped_device_gets_the_sound_untouched_again() {
    let mut m = RateMatch::new(RATE, 2);
    converted(&mut m, &tone(0, 1600));
    let s = tone(1600, 1600);
    assert_eq!(m.convert(&s, false).unwrap(), None);
}

/// A device `ppm` fast from a delay of `delay_s`, seen at each 40 ms frame of 8 kHz sound. Gives
/// the delay after `secs`: it steps by one block (8 ms).
fn hold(m: &mut RateMatch, mut delay_s: f64, ppm: f64, secs: usize) -> f64 {
    for _ in 0..secs * 25 {
        let out = converted(m, &[0.0; 320]);
        delay_s += out.len() as f64 / 8000.0 - 0.04 * (1.0 + ppm / 1e6);
        m.observe(delay_s).unwrap();
    }
    delay_s
}

#[test]
fn the_delay_stays_and_the_rate_found_outlives_a_move_and_a_stop() {
    let step_s = BLOCK as f64 / 8000.0;
    let at_rate = |m: &RateMatch| (m.applied_ppm() - 100.0).abs() < 10.0;
    let mut m = RateMatch::new(8000, 1);
    let delay_s = hold(&mut m, 0.1, 100.0, 300);
    assert!((delay_s - 0.1).abs() < step_s, "{delay_s}");
    assert!(at_rate(&m), "{}", m.applied_ppm());
    // the aligner cut the sound: another delay to keep, the same rate at once
    m.restart();
    assert!(at_rate(&m), "{}", m.applied_ppm());
    let delay_s = hold(&mut m, 0.05, 100.0, 300);
    assert!((delay_s - 0.05).abs() < step_s, "{delay_s}");
    // an underrun: untouched while it fills, then the rate at once
    m.convert(&[0.0; 320], false).unwrap();
    assert_eq!(m.applied_ppm(), 0.0);
    converted(&mut m, &[0.0; 320]);
    assert!(at_rate(&m), "{}", m.applied_ppm());
}
