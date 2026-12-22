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
    m.convert(samples, RATE, 2, true)
        .unwrap()
        .expect("it plays")
}

#[test]
fn the_sound_passes_untouched_until_it_plays() {
    let mut m = RateMatch::default();
    let s = tone(0, 1601);
    assert_eq!(m.convert(&s, RATE, 2, false).unwrap(), None);
    m.observe(0.1, None).unwrap();
    assert_eq!(m.applied_ppm(), 0.0);
}

#[test]
fn the_converter_takes_over_without_a_gap_or_a_repeat() {
    // every length of the passed sound: less than the history, and more
    for passed in [0, 10, HISTORY, 1601] {
        let mut m = RateMatch::default();
        let mut out = tone(0, passed);
        assert_eq!(m.convert(&out, RATE, 2, false).unwrap(), None);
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
    let mut m = RateMatch::default();
    converted(&mut m, &tone(0, 1600));
    let s = tone(1600, 1600);
    assert_eq!(m.convert(&s, RATE, 2, false).unwrap(), None);
}

/// 40 ms of silence at 8 kHz.
fn mono(m: &mut RateMatch, playing: bool) -> Option<Vec<f32>> {
    m.convert(&[0.0; 320], 8000, 1, playing).unwrap()
}

/// A device `ppm` fast from a delay of `delay_s`, seen at each 40 ms frame of 8 kHz sound. Gives
/// the delay after `secs`: it steps by one block (8 ms).
fn hold(m: &mut RateMatch, mut delay_s: f64, ppm: f64, secs: usize) -> f64 {
    for _ in 0..secs * 25 {
        let out = mono(m, true).expect("it plays");
        delay_s += out.len() as f64 / 8000.0 - 0.04 * (1.0 + ppm / 1e6);
        m.observe(delay_s, None).unwrap();
    }
    delay_s
}

#[test]
fn the_delay_stays_and_the_rate_found_outlives_a_move_and_a_stop() {
    let step_s = BLOCK as f64 / 8000.0;
    let at_rate = |m: &RateMatch| (m.applied_ppm() - 100.0).abs() < 10.0;
    let mut m = RateMatch::default();
    let delay_s = hold(&mut m, 0.1, 100.0, 300);
    assert!((delay_s - 0.1).abs() < step_s, "{delay_s}");
    assert!(at_rate(&m), "{}", m.applied_ppm());
    // the aligner cut the sound: another delay to keep, the same rate at once
    m.restart();
    assert!(at_rate(&m), "{}", m.applied_ppm());
    let delay_s = hold(&mut m, 0.05, 100.0, 300);
    assert!((delay_s - 0.05).abs() < step_s, "{delay_s}");
    // an underrun: untouched while it fills, then the rate at once
    mono(&mut m, false);
    assert_eq!(m.applied_ppm(), 0.0);
    mono(&mut m, true);
    assert!(at_rate(&m), "{}", m.applied_ppm());
}

#[test]
fn sound_without_a_rate_or_channels_passes_untouched() {
    let mut m = RateMatch::default();
    assert_eq!(m.convert(&[0.5; 4], 0, 2, true).unwrap(), None);
    assert_eq!(m.convert(&[0.5; 4], RATE, 0, true).unwrap(), None);
}

#[test]
fn only_the_history_waits_while_nothing_plays() {
    let mut m = RateMatch::default();
    m.convert(&tone(0, 1600), RATE, 2, false).unwrap();
    assert_eq!(m.waiting, tone(1600 - HISTORY, HISTORY));
}

#[test]
fn sound_of_another_rate_or_channel_count_starts_over() {
    for (rate, ch) in [(44_100, 2), (RATE, 1)] {
        let mut m = RateMatch::default();
        converted(&mut m, &tone(0, 1600));
        let s = vec![0.5; 1600 * ch];
        let got = m.convert(&s, rate, ch, true).unwrap();
        let fresh = RateMatch::default().convert(&s, rate, ch, true).unwrap();
        assert_eq!(got, fresh, "{rate} Hz, {ch} channels");
    }
}

#[test]
fn the_delay_to_keep_is_the_mean_of_a_whole_second_also_after_a_move() {
    let settling = |m: &RateMatch| {
        let r = m.running.as_ref().expect("it plays");
        matches!(r.steer, Steer::Settling { .. })
    };
    let mut m = RateMatch::default();
    for _ in 0..2 {
        hold(&mut m, 0.1, 0.0, 3);
        assert!(!settling(&m));
        m.restart();
        for n in 1..=24 {
            mono(&mut m, true);
            m.observe(0.1, None).unwrap();
            assert!(settling(&m), "after {n} of 25 frames");
        }
        mono(&mut m, true);
        mono(&mut m, true);
        m.observe(0.1, None).unwrap();
        assert!(!settling(&m));
    }
}

#[test]
fn the_rate_found_is_logged_once() {
    let text = crate::present::tests_logged(|| {
        hold(&mut RateMatch::default(), 0.1, 100.0, 90);
    });
    assert_eq!(
        text.matches("ppm against the source's").count(),
        1,
        "{text}"
    );
}

/// Four seconds of 40 ms frames at a steady delay of 0.1 s; one callback leaves `low_ms` queued.
/// Gives the rate it then steers with (ppm, + = to fill the queue).
fn steered(low_ms: u64) -> f64 {
    let mut m = RateMatch::default();
    for n in 0..100 {
        mono(&mut m, true);
        // one low callback is enough, the others leave more
        let ms = if n == 5 { low_ms } else { 50 };
        m.observe(0.1, Some(Duration::from_millis(ms))).unwrap();
    }
    m.applied_ppm()
}

#[test]
fn a_start_that_left_too_little_queued_is_raised() {
    assert!(steered(50).abs() < 1e-9, "enough was left: the delay stays");
    assert!(steered(20).abs() < 1e-9, "the margin itself is enough");
    assert!(
        steered(4) > 1.0,
        "16 ms short: the sound is stretched to fill the queue"
    );
}

#[test]
fn a_sample_that_is_no_number_silences_only_itself() {
    let mut clean = tone(0, 1600);
    clean[801] = 0.0;
    let mut broken = clean.clone();
    broken[801] = f32::NAN;
    let play = |s: &[f32]| converted(&mut RateMatch::default(), s);
    assert_eq!(play(&broken), play(&clean));
}
