use super::*;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// Stands in for the sound card: what it answers to each write, `usize::MAX` = takes all of it.
struct Stand {
    answers: RefCell<VecDeque<Result<usize, i32>>>,
    taken: RefCell<Vec<i16>>,
    recovered: RefCell<Vec<i32>>,
    stood: Duration,
    queued: i64,
    /// Asked whether it runs: how often it still says no.
    starts_after: Cell<u32>,
    played_out: Cell<bool>,
}

/// It says it stood still for 40 ms when it is found to, and has 100 ms queued.
impl Default for Stand {
    fn default() -> Self {
        Self {
            answers: RefCell::default(),
            taken: RefCell::default(),
            recovered: RefCell::default(),
            stood: Duration::from_millis(40),
            queued: 4800,
            starts_after: Cell::default(),
            played_out: Cell::default(),
        }
    }
}

impl Stand {
    fn answering(answers: &[Result<usize, i32>]) -> Self {
        Self {
            answers: RefCell::new(answers.iter().copied().collect()),
            ..Self::default()
        }
    }
}

impl Output for Stand {
    fn write(&self, stereo: &[i16]) -> alsa::Result<usize> {
        let answer = self.answers.borrow_mut().pop_front();
        let frames = answer
            .unwrap_or(Ok(usize::MAX))
            .map_err(|errno| alsa::Error::new("snd_pcm_writei", errno))?
            .min(stereo.len() / 2);
        self.taken.borrow_mut().extend(&stereo[..frames * 2]);
        Ok(frames)
    }

    fn recover(&self, e: alsa::Error) -> Duration {
        self.recovered.borrow_mut().push(e.errno());
        self.stood
    }

    fn running(&self) -> bool {
        let left = self.starts_after.get();
        self.starts_after.set(left.saturating_sub(1));
        left == 0
    }

    fn queued(&self) -> i64 {
        self.queued
    }

    fn play_out(&self) {
        self.played_out.set(true);
    }
}

fn block() -> Vec<i16> {
    (0..2048).collect()
}

#[test]
fn a_whole_write_is_one_write() {
    let card = Stand::default();
    let mut fed = Instant::now();
    let before = fed;
    assert_eq!(write_all(&card, &block(), &mut fed).unwrap(), None);
    assert!(fed > before);
    assert_eq!(*card.taken.borrow(), block());
    assert!(card.recovered.borrow().is_empty());
}

fn long_ago() -> Instant {
    Instant::now() - Duration::from_secs(5)
}

/// A card that hung says when its stream began, weeks ago (vstack#151): it did play until the last
/// write it took whole. A part of a write does not count, the underrun that cut it was before.
#[test]
fn a_card_cannot_have_stood_still_while_it_took_our_writes() {
    let mut card = Stand::answering(&[Ok(300), Err(libc::EIO)]);
    card.stood = Duration::from_secs(1000);
    let mut fed = long_ago();
    let last = fed;
    assert_eq!(write_all(&card, &block(), &mut fed).unwrap(), Some(last));
}

/// ALSA takes fewer frames when an underrun cuts the write: the rest belongs to the next one.
#[test]
fn a_write_that_was_cut_goes_on_where_it_stopped() {
    let card = Stand::answering(&[Ok(300), Err(libc::EPIPE), Ok(1), Ok(usize::MAX)]);
    std::thread::sleep(card.stood);
    let mut fed = long_ago();
    let since = write_all(&card, &block(), &mut fed).unwrap();
    let ago = since.expect("it stood").elapsed();
    assert!(
        (card.stood..Duration::from_secs(3)).contains(&ago),
        "{ago:?}"
    );
    assert!(fed.elapsed() < Duration::from_secs(1), "the rest was taken");
    assert_eq!(*card.taken.borrow(), block());
    assert_eq!(*card.recovered.borrow(), [libc::EPIPE]);
}

#[test]
fn a_card_that_fails_twice_in_a_block_is_an_error() {
    let card = Stand::answering(&[Err(libc::EPIPE), Err(libc::ENODEV)]);
    let e = write_all(&card, &block(), &mut long_ago()).unwrap_err();
    assert!(format!("{e:#}").contains("after recover"), "{e:#}");
    assert_eq!(*card.recovered.borrow(), [libc::EPIPE]);
}

struct Rig {
    dir: tempfile::TempDir,
    pilot: Pilot,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pilot = Self::painter(&dir);
        Self { dir, pilot }
    }

    fn painter(dir: &tempfile::TempDir) -> Pilot {
        let params = AudioParams::rig60();
        Pilot::new(dir.path().join("tones"), &params, Instant::now(), true)
    }

    fn ask(&self, text: &str) {
        std::fs::write(self.dir.path().join("tones"), text).unwrap();
    }

    /// The rows of the events file: event, time, samples, detail.
    fn events(&self) -> Vec<(String, i64, u64, String)> {
        let text = std::fs::read_to_string(self.dir.path().join("tones.csv")).unwrap();
        let (first, rows) = text.split_once('\n').unwrap();
        assert_eq!(first, EVENTS_HEADER.trim_end());
        rows.lines()
            .map(|row| {
                let f: Vec<&str> = row.split(',').collect();
                assert_eq!(f.len(), 4, "{row}");
                (
                    f[0].into(),
                    f[1].parse().unwrap(),
                    f[2].parse().unwrap(),
                    f[3].into(),
                )
            })
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.events().into_iter().map(|e| e.0).collect()
    }
}

fn wall_ns() -> i64 {
    crate::probe::clock_ns(Instant::now(), true)
}

#[test]
fn without_a_request_every_block_goes_out_as_it_is() {
    let (mut rig, card) = (Rig::new(), Stand::default());
    rig.pilot.play(&card, &block()).unwrap();
    rig.pilot.finish(&card).unwrap();
    assert_eq!(*card.taken.borrow(), block());
    assert!(!card.played_out.get());
    assert_eq!(rig.names(), ["start"]);
}

#[test]
fn a_file_switches_the_tones_on_and_off() {
    let (mut rig, card) = (Rig::new(), Stand::default());
    rig.ask("60");
    let before = wall_ns();
    rig.pilot.play(&card, &SILENCE).unwrap();
    let after = wall_ns();
    for _ in 0..4 {
        rig.pilot.play(&card, &SILENCE).unwrap();
    }
    std::fs::remove_file(rig.dir.path().join("tones")).unwrap();
    for _ in 0..4 {
        rig.pilot.play(&card, &SILENCE).unwrap();
    }
    assert!(card.taken.borrow()[2 * 4096..2 * 5120]
        .iter()
        .any(|s| *s > 1500));
    assert_eq!(card.taken.borrow()[2 * 8192..], SILENCE);
    let events = rig.events();
    assert_eq!(rig.names(), ["start", "asked", "on", "off"]);
    assert_eq!(events[1].3, "17527+18428 Hz at -30 dBFS for 60 s");
    // the first sample plays when the 100 ms that are queued have played
    let on = events[2].1 - 100_000_000;
    assert!((before..=after).contains(&on), "{before} {on} {after}");
    // the fade takes 2401 frames, so it ends with frame 353 of the third block
    let off = events[3].1 - 100_000_000 - 353 * 1_000_000_000 / 48_000;
    assert!((after..=wall_ns()).contains(&off), "{after} {off}");
}

#[test]
fn a_wrong_request_is_told_once_and_nothing_sounds() {
    let (mut rig, card) = (Rig::new(), Stand::default());
    rig.ask("loud");
    for _ in 0..3 {
        rig.pilot.play(&card, &SILENCE).unwrap();
    }
    assert!(card.taken.borrow().iter().all(|s| *s == 0));
    assert_eq!(rig.names(), ["start", "refused"]);
    assert_eq!(rig.events()[1].3, "'loud' is not a number of seconds");
}

#[test]
fn a_file_that_cannot_be_read_is_told_once_and_ends_the_tones() {
    let (mut rig, card) = (Rig::new(), Stand::default());
    rig.ask("60");
    rig.pilot.play(&card, &SILENCE).unwrap();
    let path = rig.dir.path().join("tones");
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    for _ in 0..5 {
        rig.pilot.play(&card, &SILENCE).unwrap();
    }
    assert_eq!(rig.names(), ["start", "asked", "on", "refused", "off"]);
    assert!(rig.events()[3].3.starts_with("cannot read "));
    // then words, but wrong ones
    rig.ask("loud");
    rig.pilot.play(&card, &SILENCE).unwrap();
    assert_eq!(rig.names().last().unwrap(), "refused");
    assert_eq!(rig.names().len(), 6);
}

/// The hole is as long as the card stood still, until it runs again, and the phase goes on after
/// the last frame it took.
#[test]
fn an_underrun_is_told_with_its_time_and_size() {
    let mut rig = Rig::new();
    let card = Stand::answering(&[Ok(usize::MAX), Ok(usize::MAX), Ok(100), Err(libc::EPIPE)]);
    let clean = Stand::default();
    let mut other = Rig::new();
    for r in [&rig, &other] {
        r.ask("60");
    }
    rig.pilot.play(&card, &SILENCE).unwrap();
    rig.pilot.play(&card, &SILENCE).unwrap();
    card.starts_after.set(1);
    std::thread::sleep(card.stood);
    let before = wall_ns();
    rig.pilot.play(&card, &SILENCE).unwrap();
    let found = wall_ns();
    assert_eq!(rig.names(), ["start", "asked", "on"], "it does not run yet");
    std::thread::sleep(Duration::from_millis(100));
    rig.pilot.play(&card, &SILENCE).unwrap();
    let runs = wall_ns();
    for _ in 0..4 {
        other.pilot.play(&clean, &SILENCE).unwrap();
    }
    assert_eq!(*card.taken.borrow(), *clean.taken.borrow());

    let events = rig.events();
    assert_eq!(rig.names(), ["start", "asked", "on", "underrun"]);
    let (_, ts, samples, detail) = &events[3];
    // the 40 ms that it says, and the 100 ms until it runs again
    let began = before - 40_000_000;
    assert!((began..found).contains(ts), "{began} {ts} {found}");
    let longest = (runs - began) as u64 * 48 / 1_000_000;
    assert!((6720..=longest).contains(samples), "{samples}, {longest}");
    assert_eq!(detail, "number 1 since the start");

    card.answers.borrow_mut().push_back(Err(libc::EPIPE));
    rig.pilot.play(&card, &SILENCE).unwrap();
    rig.pilot.play(&card, &SILENCE).unwrap();
    assert_eq!(rig.names().len(), 5, "told once each");
    assert_eq!(rig.events()[4].3, "number 2 since the start");
}

/// The hole that a lost card makes begins with the last write it took.
#[test]
fn a_lost_card_is_told() {
    let mut rig = Rig::new();
    let card = Stand::answering(&[Ok(usize::MAX), Err(libc::ENODEV), Err(libc::ENODEV)]);
    rig.ask("60");
    let before = wall_ns();
    rig.pilot.play(&card, &SILENCE).unwrap();
    let fed = wall_ns();
    std::thread::sleep(Duration::from_millis(100));
    assert!(rig.pilot.play(&card, &SILENCE).is_err());
    assert_eq!(rig.names(), ["start", "asked", "on", "lost"]);
    let (_, ts, _, detail) = &rig.events()[3];
    assert!(
        (before - 90_000_000..=fed + 5_000_000).contains(ts),
        "{before} {ts} {fed}"
    );
    assert!(detail.contains("ALSA writei after recover"), "{detail}");
}

#[test]
fn a_new_request_while_it_sounds_is_told() {
    let (mut rig, card) = (Rig::new(), Stand::default());
    for text in ["60", "90"] {
        rig.ask(text);
        rig.pilot.play(&card, &SILENCE).unwrap();
        rig.pilot.play(&card, &SILENCE).unwrap();
    }
    assert_eq!(rig.names(), ["start", "asked", "on", "asked"]);
    assert_eq!(rig.events()[3].3, "17527+18428 Hz at -30 dBFS for 90 s");
}

#[test]
fn an_events_file_that_was_cleaned_away_is_made_again() {
    let (mut rig, card) = (Rig::new(), Stand::default());
    std::fs::remove_file(rig.dir.path().join("tones.csv")).unwrap();
    rig.ask("60");
    rig.pilot.play(&card, &SILENCE).unwrap();
    assert_eq!(rig.names(), ["asked", "on"]);
}

/// The fade is written but has not played: closing the card now would cut it.
#[test]
fn a_painter_that_stops_right_after_the_tones_lets_the_fade_play() {
    for (queued, waits) in [(480_000, true), (0, false)] {
        let mut rig = Rig::new();
        let card = Stand {
            queued,
            ..Stand::default()
        };
        rig.ask("60");
        rig.pilot.play(&card, &SILENCE).unwrap();
        rig.ask("0");
        rig.pilot.play(&card, &SILENCE).unwrap();
        rig.pilot.play(&card, &SILENCE).unwrap();
        assert_eq!(rig.names(), ["start", "asked", "on", "off"]);
        std::thread::sleep(Duration::from_millis(30));
        rig.pilot.finish(&card).unwrap();
        assert_eq!(card.played_out.get(), waits, "{queued}");
        assert_eq!(rig.names().len(), 4);
    }
}

#[test]
fn a_painter_that_stops_fades_the_tones_out() {
    let (mut rig, card) = (Rig::new(), Stand::default());
    rig.ask("60");
    for _ in 0..4 {
        rig.pilot.play(&card, &SILENCE).unwrap();
    }
    rig.pilot.finish(&card).unwrap();
    assert!(card.played_out.get());
    assert_eq!(rig.names(), ["start", "asked", "on", "off"]);
    assert_eq!(card.taken.borrow().last(), Some(&0));
}

#[test]
fn the_events_of_a_painter_before_stay() {
    let rig = Rig::new();
    let _again = Rig::painter(&rig.dir);
    assert_eq!(rig.names(), ["start", "start"]);
}

#[test]
fn the_time_between_two_stamps() {
    let at = |tv_sec, tv_nsec| libc::timespec { tv_sec, tv_nsec };
    let half = Duration::from_millis(500);
    assert_eq!(between(at(3, 800_000_000), at(4, 300_000_000)), half);
    assert_eq!(
        between(at(4, 300_000_000), at(3, 800_000_000)),
        Duration::ZERO
    );
}

/// The whole emitter through the real ALSA library: its `file` device writes into a pipe, so what
/// the test reads is what a sound card would get.
#[test]
fn through_alsa_the_tones_sound_under_the_markers() {
    use crate::qpsk_marker::decode_markers;

    let dir = tempfile::tempdir().unwrap();
    let pipe = dir.path().join("pcm");
    let path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
    // SAFETY: a valid path, ended by a zero.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let request = dir.path().join("tones");
    std::fs::write(&request, "60").unwrap();

    let (frame, refresh) = (Arc::new(AtomicU32::new(7)), Arc::new(AtomicU64::new(1)));
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (pipe, stop) = (pipe.clone(), stop.clone());
        let (request, refresh) = (request.clone(), refresh.clone());
        std::thread::spawn(move || {
            let mut pcm = File::open(pipe).unwrap();
            let mut all = vec![0u8; 4 * 96_000];
            pcm.read_exact(&mut all[..4 * 24_000]).unwrap();
            refresh.store(31, Ordering::Relaxed);
            pcm.read_exact(&mut all[4 * 24_000..]).unwrap();
            std::fs::remove_file(request).unwrap();
            // what the pipe and the library still hold, and the fade
            let mut rest = vec![0u8; 4 * 96_000];
            pcm.read_exact(&mut rest).unwrap();
            stop.store(true, Ordering::Relaxed);
            std::io::copy(&mut pcm, &mut std::io::sink()).unwrap();
            (all, rest)
        })
    };
    let emitter = QpskEmitter::spawn(
        format!("file:FILE={},FORMAT=raw", pipe.display()),
        AudioParams::rig60(),
        frame,
        refresh,
        stop,
        Instant::now(),
        true,
        30,
        None,
        request.clone(),
    )
    .unwrap();
    let (all, rest) = reader.join().unwrap();
    assert_eq!(emitter.death_reason(), None);
    assert_eq!(emitter.join().len(), 1);

    let left: Vec<f32> = all
        .chunks(4)
        .map(|f| f32::from(i16::from_le_bytes([f[0], f[1]])) / 32767.0)
        .collect();
    let found = decode_markers(&left, &AudioParams::rig60(), 0.5);
    assert_eq!(
        found.len(),
        1,
        "the marker is read under the tones: {found:?}"
    );
    // the tones from the first frame on, faded in: silence but for them before the marker
    let quiet = &left[2400..24_000];
    let peak = quiet.iter().fold(0f32, |a, b| a.max(b.abs()));
    assert!((0.06..0.0635).contains(&peak), "{peak}");
    assert!(rest[4 * 90_000..].iter().all(|b| *b == 0), "off");
    let events = std::fs::read_to_string(dir.path().join("tones.csv")).unwrap();
    let names: Vec<&str> = events
        .lines()
        .skip(1)
        .map(|r| r.split(',').next().unwrap())
        .collect();
    assert_eq!(names, ["start", "asked", "on", "off"], "{events}");
}
