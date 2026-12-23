use super::*;

const RATE: u32 = 48_000;
const MARKER: f64 = 0.8;

fn ask(text: &str) -> Result<Option<Request>, String> {
    parse_request(text, RATE, MARKER)
}

fn tones(text: &str) -> ToneSet {
    ask(text).expect("a request").expect("on").tones
}

fn left(block: &[i16]) -> Vec<f64> {
    block
        .chunks(2)
        .map(|f| f64::from(f[0]) / f64::from(i16::MAX))
        .collect()
}

/// How strong a frequency is in a stretch that starts with frame `from`, and its phase (turns)
/// against a sine that began with frame 0.
fn heard(part: &[f64], hz: u32, from: usize) -> (f64, f64) {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, s) in part.iter().enumerate() {
        let w = 2.0 * PI * f64::from(hz) * (from + i) as f64 / f64::from(RATE);
        re += s * w.sin();
        im += s * w.cos();
    }
    let n = part.len() as f64 / 2.0;
    ((re / n).hypot(im / n), im.atan2(re) / (2.0 * PI))
}

#[test]
fn a_number_of_seconds_asks_for_the_two_usual_tones() {
    let r = ask(" 5400\n").unwrap().unwrap();
    assert_eq!(r.time, Duration::from_secs(5400));
    assert_eq!(r.tones.freqs_hz, [17_527, 18_428]);
    assert!((r.tones.amplitude - 0.031_623).abs() < 1e-6, "{r:?}");
    assert_eq!(r.describe(), "17527+18428 Hz at -30 dBFS for 5400 s");
}

#[test]
fn level_and_frequencies_can_be_named() {
    let r = ask("60 freqs=1000 level=-20").unwrap().unwrap();
    assert_eq!(r.tones.freqs_hz, [1000]);
    assert!((r.tones.amplitude - 0.1).abs() < 1e-12);
    assert_eq!(r.describe(), "1000 Hz at -20 dBFS for 60 s");
}

#[test]
fn zero_is_off() {
    assert_eq!(ask("0"), Ok(None));
}

#[test]
fn a_wrong_request_is_refused_with_its_reason() {
    for (text, reason) in [
        ("on", "'on' is not a number of seconds"),
        ("-5", "'-5' is not a number of seconds"),
        ("60 loud", "'loud' is not known"),
        ("60 volume=3", "'volume=3' is not known"),
        ("60 level=x", "level 'x' is not a number"),
        ("60 freqs=100,x", "'x' is not a frequency"),
        ("60 freqs=0", "0 Hz does not fit"),
        ("60 freqs=24000", "24000 Hz does not fit"),
        ("60 freqs=1,2,3,4,5", "more than 4 tones"),
        ("14401", "longer than the 14400 s"),
        ("60 level=-19.9", "does not fit: with"),
        ("60 level=NaN", "does not fit: with"),
        ("60 level=inf", "does not fit: with"),
        ("60 level=-inf", "does not fit: with"),
        ("60 level=-26 freqs=1,2,3,4", "does not fit: with"),
    ] {
        let e = ask(text).expect_err(text);
        assert!(e.contains(reason), "{text}: {e}");
    }
}

#[test]
fn what_just_fits_is_taken() {
    for text in [
        "14400",
        "1 freqs=23999",
        "1 freqs=1,2,3,4 level=-27",
        "1 level=-20",
    ] {
        assert!(ask(text).expect(text).is_some(), "{text}");
    }
}

fn file(text: &str, written_s: u64, age_s: u64) -> Option<RequestFile> {
    Some(RequestFile {
        text: text.into(),
        written: SystemTime::UNIX_EPOCH + Duration::from_secs(written_s),
        age: Duration::from_secs(age_s),
    })
}

fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[test]
fn without_a_file_nothing_is_wanted() {
    let mut c = ToneControl::default();
    c.look(None, s(1), RATE, MARKER).unwrap();
    assert_eq!(c.wanted(s(1)), None);
}

#[test]
fn a_request_ends_by_itself_and_stays_ended() {
    let mut c = ToneControl::default();
    c.look(file("60", 1000, 0), s(5), RATE, MARKER).unwrap();
    assert!(c.wanted(s(5)).is_some());
    // the same file again, its age as a stepped clock shows it: the end does not move
    c.look(file("60", 1000, 0), s(64), RATE, MARKER).unwrap();
    assert!(c.wanted(s(64)).is_some());
    assert_eq!(c.wanted(s(65)), None);
    c.look(file("60", 1000, 0), s(70), RATE, MARKER).unwrap();
    assert_eq!(c.wanted(s(70)), None);
}

#[test]
fn a_painter_that_starts_again_goes_on_for_what_is_left() {
    let mut c = ToneControl::default();
    c.look(file("60", 1000, 50), s(1), RATE, MARKER).unwrap();
    assert!(c.wanted(s(10)).is_some());
    assert_eq!(c.wanted(s(11)), None);
    let mut c = ToneControl::default();
    let over = c.look(file("60", 1000, 60), s(1), RATE, MARKER);
    let e = over.expect_err("nothing is left");
    assert!(e.contains("60 s: its time is over"), "{e}");
    assert_eq!(c.wanted(s(1)), None);
}

#[test]
fn a_request_that_is_taken_is_answered_once() {
    let mut c = ToneControl::default();
    let mut look = |f| c.look(f, s(0), RATE, MARKER).unwrap();
    let asked = Some("17527+18428 Hz at -30 dBFS for 60 s".to_string());
    assert_eq!(look(file("60", 1000, 0)), asked);
    assert_eq!(look(file("60", 1000, 0)), None);
    assert_eq!(look(file("0", 1001, 0)), None);
    assert_eq!(look(None), None);
    assert_eq!(look(file("60", 1000, 0)), asked);
}

#[test]
fn the_same_words_written_again_ask_again() {
    let mut c = ToneControl::default();
    c.look(file("60", 1000, 0), s(0), RATE, MARKER).unwrap();
    c.look(file("60", 1050, 0), s(50), RATE, MARKER).unwrap();
    assert!(c.wanted(s(109)).is_some());
    assert_eq!(c.wanted(s(110)), None);
}

#[test]
fn a_file_that_is_gone_or_says_zero_ends_it() {
    for gone in [None, file("0", 1010, 0)] {
        let mut c = ToneControl::default();
        c.look(file("60", 1000, 0), s(0), RATE, MARKER).unwrap();
        c.look(gone, s(10), RATE, MARKER).unwrap();
        assert_eq!(c.wanted(s(10)), None);
    }
}

#[test]
fn a_file_that_is_just_being_written_changes_nothing() {
    let mut c = ToneControl::default();
    c.look(file("60", 1000, 0), s(0), RATE, MARKER).unwrap();
    c.look(file("\n", 1010, 0), s(10), RATE, MARKER).unwrap();
    assert!(c.wanted(s(10)).is_some());
}

#[test]
fn a_wrong_file_ends_what_ran_and_is_told_once() {
    let mut c = ToneControl::default();
    c.look(file("60", 1000, 0), s(0), RATE, MARKER).unwrap();
    assert!(c.look(file("abc", 1010, 0), s(10), RATE, MARKER).is_err());
    assert_eq!(c.wanted(s(10)), None);
    assert_eq!(c.look(file("abc", 1010, 1), s(11), RATE, MARKER), Ok(None));
    assert!(c.look(file("abc", 1020, 0), s(20), RATE, MARKER).is_err());
}

#[test]
fn off_leaves_every_sample_as_it_is() {
    let mut t = Tones::new(RATE);
    let mut block: Vec<i16> = (0..2048)
        .map(|i| (i * 31 % 60_000 - 30_000) as i16)
        .collect();
    let before = block.clone();
    assert_eq!(t.add(&mut block, None), []);
    assert_eq!(block, before);
    assert!(!t.sounding());
}

#[test]
fn both_sides_carry_each_tone_at_its_level() {
    let set = tones("60");
    let mut t = Tones::new(RATE);
    t.add(&mut vec![0; 9600], Some(&set));
    let mut second = vec![0i16; 2 * RATE as usize];
    assert_eq!(t.add(&mut second, Some(&set)), []);
    assert!(second.chunks(2).all(|f| f[0] == f[1]));
    for hz in [17_527, 18_428] {
        let (level, _) = heard(&left(&second), hz, 0);
        assert!((level - 0.031_623).abs() < 2e-5, "{hz} Hz: {level}");
    }
}

/// The painter runs for months: whole numbers, so not even the last bit drifts.
#[test]
fn after_a_year_the_tones_are_the_same() {
    let set = tones("60");
    let year = u64::from(RATE) * 3600 * 24 * 365;
    for frame in 0..1000 {
        let (now, then) = (sample(&set, RATE, frame), sample(&set, RATE, year + frame));
        assert_eq!(now.to_bits(), then.to_bits(), "{frame}");
    }
}

/// The phase goes on over blocks of any length, over a marker, and is that of the count of all
/// frames, also those from before the tones.
#[test]
fn the_phase_never_jumps() {
    let set = tones("60");
    let mut t = Tones::new(RATE);
    let mut all = Vec::new();
    for (i, frames) in [777, 1024, 1086, 1, 1024, 5000, 1024, 9000]
        .iter()
        .enumerate()
    {
        let mut block = vec![0i16; frames * 2];
        if i == 2 {
            block.fill(5000);
        }
        let marker = block.clone();
        t.add(&mut block, (i > 0).then_some(&set));
        for (b, m) in block.iter_mut().zip(marker) {
            *b -= m;
        }
        all.extend(block);
    }
    let all = left(&all);
    let from = 777 + 2400;
    for (at, got) in all.iter().enumerate().skip(from) {
        let want = sample(&set, RATE, at as u64);
        assert!((got - want).abs() < 4e-5, "frame {at}: {got}, not {want}");
    }
    let (_, phase) = heard(&all[all.len() - 9000..], 17_527, all.len() - 9000);
    assert!(phase.abs() < 0.01, "{phase}");
}

/// No step at either end: from one frame to the next the loudness changes by little.
#[test]
fn it_fades_in_and_out() {
    let set = tones("60 freqs=1000 level=-20");
    let mut t = Tones::new(RATE);
    let mut up = vec![0i16; 2 * 4800];
    assert_eq!(t.add(&mut up[200..], Some(&set)), [Edge::On(0)]);
    let mut down = vec![0i16; 2 * 4800];
    assert_eq!(t.add(&mut down, None), [Edge::Off(2401)]);
    assert!(!t.sounding());
    let (up, down) = (left(&up), left(&down));
    // the loudest sample of each period of 48
    let loud = |s: &[f64]| -> Vec<f64> {
        s.chunks(48)
            .map(|p| p.iter().fold(0.0, |a, b| b.abs().max(a)))
            .collect()
    };
    let (rise, fall) = (loud(&up[100..2500]), loud(&down[..2400]));
    assert!(rise.windows(2).all(|w| w[0] < w[1] + 1e-3), "{rise:?}");
    assert!(fall.windows(2).all(|w| w[0] + 1e-3 > w[1]), "{fall:?}");
    assert!(rise[0] < 0.001 && fall[49] < 0.001, "{rise:?} {fall:?}");
    assert!((rise[25] - 0.05).abs() < 0.005, "half way: {}", rise[25]);
    assert!((loud(&up[2500..])[0] - 0.1).abs() < 0.001);
    assert!(down[2401..].iter().all(|s| *s == 0.0));
}

#[test]
fn another_set_comes_after_the_first_has_faded_out() {
    let (one, two) = (tones("60 freqs=1000"), tones("60 freqs=2000"));
    let mut t = Tones::new(RATE);
    t.add(&mut vec![0; 9600], Some(&one));
    let mut block = vec![0i16; 2 * 9600];
    let edges = t.add(&mut block, Some(&two));
    assert_eq!(edges, [Edge::Off(2401), Edge::On(2401)]);
    let end = left(&block);
    let end = &end[4801..];
    assert!(heard(end, 1000, 0).0 < 1e-3);
    assert!((heard(end, 2000, 0).0 - 0.031_623).abs() < 1e-3);
}

/// A request taken back in the middle of the fade and given again: it turns round without an end.
#[test]
fn a_fade_can_turn_round() {
    let set = tones("60");
    let mut t = Tones::new(RATE);
    assert_eq!(t.add(&mut vec![0; 2 * 1000], Some(&set)), [Edge::On(0)]);
    assert_eq!(t.add(&mut vec![0; 2 * 500], None), []);
    assert_eq!(t.add(&mut vec![0; 2 * 500], Some(&set)), []);
    assert_eq!(t.add(&mut vec![0; 2 * 1000], None), []);
    assert_eq!(t.add(&mut vec![0; 2 * 1000], None), [Edge::Off(1)]);
}

/// The loudest that is allowed over the loudest marker does not wrap round.
#[test]
fn marker_and_tones_never_clip() {
    let set = tones("60 level=-14 freqs=12000");
    assert!((set.amplitude - 0.199_526).abs() < 1e-6);
    for sign in [1.0, -1.0] {
        let mut t = Tones::new(RATE);
        t.add(&mut vec![0; 9600], Some(&set));
        let peak = (sign * MARKER * f64::from(i16::MAX)) as i16;
        let mut block = vec![peak; 9600];
        t.add(&mut block, Some(&set));
        let far = block
            .iter()
            .map(|s| f64::from(*s) * sign)
            .fold(f64::MIN, f64::max);
        let near = block
            .iter()
            .map(|s| f64::from(*s) * sign)
            .fold(f64::MAX, f64::min);
        assert!((far / f64::from(i16::MAX) - 0.9995).abs() < 1e-3, "{far}");
        assert!((near / f64::from(i16::MAX) - 0.6005).abs() < 1e-3, "{near}");
    }
}

#[test]
fn a_row_has_four_fields_whatever_the_detail_says() {
    assert_eq!(EVENTS_HEADER.matches(',').count(), 3);
    assert_eq!(event_row("on", 12, 0, "a b"), "on,12,0,a b\n");
    assert_eq!(
        event_row("refused", -1, 7, "a,b\nc"),
        "refused,-1,7,a;b;c\n"
    );
}

#[test]
fn a_time_in_samples() {
    assert_eq!(samples_in(Duration::from_millis(10), RATE), 480);
    assert_eq!(samples_in(Duration::from_nanos(20_833), RATE), 0);
    assert_eq!(samples_in(Duration::from_nanos(20_834), RATE), 1);
}
