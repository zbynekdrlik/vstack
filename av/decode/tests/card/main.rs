//! Streams decoded on a real card into a share, and looked at from there. Every test needs a card
//! that decodes H.264, those with a [`Studio`] one that encodes too, and fails without it. CI has no
//! card and does not run them; `.claude/rules/card-decode.md` says how to.
#![cfg(target_os = "linux")]

#[path = "../../../encode/tests/card/scene.rs"]
mod scene;
mod screen;
#[path = "../../../compute/tests/it/shader.rs"]
mod shader;
mod stream;
mod studio;

use std::time::Instant;

use card_decode::{CardDecoder, Choice, Damage, DecodeError, Outcome};
use card_share::{PixelFormat, ShareError, ShareName, ShareSpec, MIN_SLOTS};
use screen::{Screen, LIMIT};
use stream::{all_kinds, chain, size};
use studio::Studio;

const INHERITED: Outcome = Outcome::Damaged(Damage::Inherited);
const MISSING: Outcome = Outcome::Damaged(Damage::Missing);
const BROKEN: Outcome = Outcome::Damaged(Damage::Broken);

/// A decoder and whoever looks at its share.
struct Stage {
    // The screen goes first: its pictures are the decoder's.
    screen: Screen,
    decoder: CardDecoder,
    _folder: tempfile::TempDir,
}

fn spec(width: u32, height: u32) -> ShareSpec {
    ShareSpec {
        width,
        height,
        format: PixelFormat::Yuv420,
        slots: MIN_SLOTS,
    }
}

fn stage(width: u32, height: u32) -> Stage {
    let folder = tempfile::tempdir().expect("a folder");
    let name = ShareName::under(folder.path(), "final").expect("a name");
    let spec = spec(width, height);
    let decoder = CardDecoder::open(c"card-decode's tests", &Choice::Best, &name, &spec, None);
    Stage {
        decoder: decoder.expect("a card that decodes H.264"),
        screen: Screen::new(&name),
        _folder: folder,
    }
}

impl Stage {
    fn decode(&mut self, unit: &[u8], due_ns: i64) -> Outcome {
        self.decoder.decode(unit, Some(due_ns)).expect("the card")
    }

    /// Feeds a unit that has to be unreadable, with these words in the reason.
    fn unreadable(&mut self, unit: &[u8], words: &str) {
        let outcome = self.decode(unit, 0);
        match &outcome {
            Outcome::Damaged(Damage::Unreadable(why)) if why.contains(words) => {}
            _ => panic!("{outcome:?}, not {words}"),
        }
    }
}

/// Bit for bit, in the order of showing, each with the time of its own unit.
#[test]
fn every_picture_is_what_ffmpeg_shows() {
    for (kind, sample) in all_kinds() {
        let mut stage = stage(320, 240);
        let mut shown = Vec::new();
        for (n, unit) in sample.units.iter().enumerate() {
            assert_eq!(stage.decode(unit, n as i64), Outcome::Whole, "{kind} {n}");
            shown.extend(stage.screen.new_ones());
            if !HAS_B_PICTURES.contains(&kind) {
                assert_eq!(shown.len(), n + 1, "{kind}: with its own unit");
                assert_eq!(shown[n].due_ns, n as i64, "{kind}");
            }
        }
        for (n, seen) in shown.iter().enumerate() {
            assert!(sample.is(n, &seen.planes), "{kind}: picture {n}");
        }
        // The last ones of the others wait for a picture that never comes.
        println!("{kind}: {} of {} shown", shown.len(), sample.units.len());
        assert!(shown.len() > 20, "{kind}");
        let mut times: Vec<_> = shown.iter().map(|seen| seen.due_ns).collect();
        times.sort_unstable();
        times.dedup();
        assert_eq!(
            times.len(),
            shown.len(),
            "{kind}: each has a time of its own"
        );
    }
}

const HAS_B_PICTURES: [&str; 5] = ["bframes", "bpyramid", "bstrict", "multislice", "novui"];

/// As a player shows it: the pictures after the lost one are drawn too.
#[test]
fn a_lost_picture_is_said_until_the_next_key_picture() {
    let (chain, size) = (chain(), size());
    let mut stage = stage(320, 240);
    for (n, unit) in chain.units.iter().enumerate().filter(|(n, _)| *n != 10) {
        let want = match n {
            0..=9 => Outcome::Whole,
            10 | 11 => MISSING,
            _ => INHERITED,
        };
        assert_eq!(stage.decode(unit, n as i64), want, "{n}");
        let seen = stage.screen.new_one();
        assert_eq!(seen.due_ns, n as i64);
        assert_eq!(chain.is(n, &seen.planes), n < 10, "{n}");
    }
    // The next key picture ends it. Later such a one is lost, and then the pictures after it are
    // made from those before it.
    let twice = size.units.iter().chain(&size.units);
    for (n, unit) in twice.enumerate().filter(|(n, _)| ![2, 12].contains(n)) {
        let want = match n {
            3 | 13 => MISSING,
            4 | 5 | 14.. if n < 18 => INHERITED,
            _ => Outcome::Whole,
        };
        assert_eq!(stage.decode(unit, 0), want, "{n}");
        stage.screen.new_one();
    }
}

/// The card finds it in the data itself: noise from the start, from the middle, and half of it gone.
/// One that finds nothing says so beforehand.
#[test]
fn a_spoiled_picture_is_said() {
    let chain = chain();
    for kind in ["noise", "noise at the end", "cut"] {
        let mut stage = stage(320, 240);
        for (n, unit) in chain.units.iter().enumerate() {
            let mut unit = unit.clone();
            let half = unit.len() / 2;
            match kind {
                _ if n != 10 => {}
                "noise" => noise(&mut unit[8..]),
                "noise at the end" => noise(&mut unit[half..]),
                _ => unit.truncate(half),
            }
            let want = match n {
                10 if stage.decoder.finds_spoiled() => BROKEN,
                11.. if stage.decoder.finds_spoiled() => INHERITED,
                _ => Outcome::Whole,
            };
            assert_eq!(stage.decode(&unit, n as i64), want, "{kind}: {n}");
            let seen = stage.screen.new_one();
            assert_eq!(chain.is(n, &seen.planes), n < 10, "{kind}: {n}");
        }
    }
}

/// Bytes that are the same in each run, without a start code.
fn noise(bytes: &mut [u8]) {
    let mut state = 1_u32;
    for byte in bytes {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        *byte = state as u8 | 1;
    }
}

/// What came before the first key picture is not shown, and is no damage.
#[test]
fn it_begins_with_the_first_key_picture() {
    let size = size();
    let mut stage = stage(642, 362);
    for (n, unit) in size.units.iter().enumerate().skip(2) {
        let want = if n < 6 {
            Outcome::WaitsForKey
        } else {
            Outcome::Whole
        };
        assert_eq!(stage.decode(unit, n as i64), want, "{n}");
        for seen in stage.screen.new_ones() {
            assert!(size.is(n, &seen.planes), "{n}");
        }
        let shown = (n as u64 + 1).saturating_sub(6);
        assert_eq!(stage.screen.share.offered(), shown, "{n}");
    }
}

/// As the encoder is set up anew in the middle: other parameter sets, and a key picture.
#[test]
fn a_stream_may_change_its_size() {
    let (chain, size) = (chain(), size());
    let mut stage = stage(642, 362);
    for round in 0..2 {
        for unit in &chain.units[..3] {
            assert_eq!(stage.decode(unit, 0), Outcome::Whole, "{round}");
            let [luma, _] = stage.screen.new_one().planes;
            let mean = luma.iter().map(|b| f64::from(*b)).sum::<f64>() / luma.len() as f64;
            // That of the small one, by ffmpeg's `signalstats`.
            assert!((mean - 126.1).abs() < 0.1, "{round}: {mean}");
        }
        for (n, unit) in size.units.iter().enumerate() {
            assert_eq!(stage.decode(unit, 0), Outcome::Whole, "{round}: {n}");
            assert!(size.is(n, &stage.screen.new_one().planes), "{round}: {n}");
        }
    }
}

/// Catching up: the pictures are decoded for those after them, and nobody sees them.
#[test]
fn a_picture_without_a_time_is_not_shown() {
    let chain = chain();
    let mut stage = stage(320, 240);
    for (n, unit) in chain.units.iter().enumerate() {
        let shown = n >= 20;
        let outcome = stage.decoder.decode(unit, shown.then_some(n as i64));
        assert_eq!(outcome.expect("the card"), Outcome::Whole);
        let seen = stage.screen.new_ones();
        assert_eq!(seen.len(), usize::from(shown), "{n}");
        for seen in seen {
            assert_eq!(seen.due_ns, n as i64);
            assert!(chain.is(n, &seen.planes), "{n}");
        }
    }
}

/// What cannot be shown is told with the reason, and a good stream after it is shown again.
#[test]
fn another_kind_of_stream_is_unreadable() {
    let chain = chain();
    let mut stage = stage(320, 240);
    for (stream, words) in [
        // The second of these has two words for it: of the library, which asks the card, or ours.
        (&include_bytes!("../data/ten-bits.264")[..], "profile"),
        (include_bytes!("../data/full-colour.264"), ""),
        (include_bytes!("../data/crop.264"), "cropped at the left"),
        (include_bytes!("../data/scaling.264"), "scaling matrices"),
    ] {
        for unit in &chain.units[..2] {
            assert_eq!(stage.decode(unit, 0), Outcome::Whole);
            stage.screen.new_one();
        }
        for unit in stream::units(stream) {
            stage.unreadable(&unit, words);
        }
        assert_eq!(
            stage.screen.new_ones().len(),
            0,
            "the picture before it stays"
        );
    }
    // As the units of RTMP are, with a length in front.
    stage.unreadable(b"\x00\x00\x00\x05\x65not ", "start code");
    assert_eq!(stage.decode(&[], 0), Outcome::NoPicture);
    assert_eq!(stage.decode(&chain.units[0], 0), Outcome::Whole);
}

/// No card has to decode 16x16. What it does not decode is a fault of the stream, and the next one
/// comes out whole.
#[test]
fn a_stream_can_be_too_small() {
    let chain = chain();
    let mut stage = stage(320, 240);
    let tiny = stream::units(include_bytes!("../data/tiny.264"));
    match stage.decode(&tiny[0], 0) {
        Outcome::Whole => assert_eq!(stage.screen.new_ones().len(), 1),
        Outcome::Damaged(Damage::Unreadable(why)) => assert!(why.contains("minimum"), "{why}"),
        outcome => panic!("{outcome:?}"),
    }
    assert_eq!(stage.decode(&chain.units[0], 0), Outcome::Whole);
    assert!(chain.is(0, &stage.screen.new_one().planes));
}

/// The picture parameter set may be another one for every picture, and nothing is lost by it.
#[test]
fn a_stream_may_have_several_picture_sets() {
    let sample = stream::two_picture_sets();
    let mut stage = stage(320, 240);
    for (n, unit) in sample.units.iter().enumerate() {
        assert_eq!(stage.decode(unit, 0), Outcome::Whole, "{n}");
        assert!(sample.is(n, &stage.screen.new_one().planes), "{n}");
    }
}

/// From one profile to another and back, in the same size. The validation layer looks whether what
/// was made for the one is used for the other.
#[test]
fn a_stream_may_change_its_profile() {
    let [(_, high), (_, baseline), ..] = all_kinds();
    let mut stage = stage(320, 240);
    for sample in [&high, &baseline, &high] {
        for (n, unit) in sample.units.iter().enumerate().take(4) {
            assert_eq!(stage.decode(unit, 0), Outcome::Whole, "{n}");
            assert!(sample.is(n, &stage.screen.new_one().planes), "{n}");
        }
    }
}

#[test]
fn frames_with_blocks_in_fields_are_shown() {
    let interlaced = stream::interlaced();
    let mut stage = stage(320, 240);
    for (n, unit) in interlaced.units.iter().enumerate() {
        assert_eq!(stage.decode(unit, 0), Outcome::Whole);
        assert!(interlaced.is(n, &stage.screen.new_one().planes), "{n}");
    }
}

/// The parameter sets that RTMP brings alone, and those in front of the key picture.
#[test]
fn parameter_sets_alone_have_no_picture() {
    let chain = chain();
    let first = &chain.units[0];
    let key = (first.windows(4)).position(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 5);
    let (sets, key) = first.split_at(key.expect("a key picture"));
    let mut stage = stage(320, 240);
    assert_eq!(stage.decode(key, 0), Outcome::WaitsForKey);
    assert_eq!(stage.decode(sets, 0), Outcome::NoPicture);
    assert_eq!(stage.decode(key, 0), Outcome::Whole);
    assert!(chain.is(0, &stage.screen.new_one().planes));
    assert_eq!(stage.decode(sets, 0), Outcome::NoPicture);
    assert_eq!(stage.decode(&chain.units[1], 0), Outcome::Whole);
    assert!(chain.is(1, &stage.screen.new_one().planes));
}

/// The picture of the stream it is made for: 3840x2160 with 19 Mbit/s from `card-encode`, shown in
/// 1920x1080.
#[test]
fn a_large_picture_of_card_encode_is_shown_smaller() {
    let (width, height) = (1920, 1080);
    let mut studio = Studio::new(2 * width, 2 * height, 19_000_000);
    let mut stage = stage(width, height);
    let (mut worst, mut times) = ([f64::MAX; 2], Vec::new());
    for n in 0..scene::LENGTH {
        let unit = studio.unit(n == 0);
        let start = Instant::now();
        let outcome = stage.decode(&unit, n as i64);
        times.push(start.elapsed());
        assert_eq!(outcome, Outcome::Whole, "{n}");
        let seen = stage.screen.new_one();
        let want = scene::picture(PixelFormat::Yuv420, width as usize, height as usize, n);
        for ((worst, seen), want) in worst.iter_mut().zip(&seen.planes).zip(&want) {
            *worst = worst.min(scene::psnr(seen, want));
        }
    }
    times.sort_unstable();
    let (half, most) = (times[times.len() / 2], times[times.len() - 1]);
    println!(
        "{}: {worst:.1?} dB at worst, {half:.1?} for a unit, at most {most:.1?}",
        stage.decoder.card()
    );
    assert!(worst.iter().all(|worst| *worst > 40.0), "{worst:?}");
}

/// The number that H.264 counts the pictures with goes round many times.
#[test]
fn a_long_stream_of_card_encode_stays_whole() {
    let (width, height) = (680, 362);
    let mut studio = Studio::new(width, height, 8_000_000);
    let mut stage = stage(width, height);
    let scene: Vec<_> = (0..scene::LENGTH)
        .map(|n| scene::picture(PixelFormat::Yuv420, width as usize, height as usize, n))
        .collect();
    let mut worst = f64::MAX;
    for n in 0..1000 {
        let unit = studio.unit(n == 0);
        assert_eq!(stage.decode(&unit, n), Outcome::Whole, "{n}");
        let seen = stage.screen.new_one();
        let want = &scene[n as usize % scene.len()];
        worst = worst.min(scene::psnr(&seen.planes[0], &want[0]));
    }
    println!("{worst:.1} dB at worst");
    assert!(worst > 38.0, "{worst}");
}

#[test]
fn whoever_looks_is_counted_and_sees_the_end() {
    let Stage {
        mut screen,
        mut decoder,
        _folder,
    } = stage(320, 240);
    assert_eq!(decoder.readers(), 1);
    assert!(!decoder.card().is_empty());
    let outcome = decoder.decode(&chain().units[0], Some(7));
    assert_eq!(outcome.expect("the card"), Outcome::Whole);
    drop(decoder);
    assert_eq!(screen.new_one().due_ns, 7);
    // The wake-up of the picture may come first.
    let ended = (0..2).any(|_| matches!(screen.share.wait(LIMIT), Err(ShareError::Closed)));
    assert!(ended, "the end is not seen");
}

#[test]
fn what_cannot_be_opened_is_told() {
    let folder = tempfile::tempdir().expect("a folder");
    let name = ShareName::under(folder.path(), "final").expect("a name");
    let open = |choice, spec: &ShareSpec| {
        let opened = CardDecoder::open(c"card-decode's tests", &choice, &name, spec, None);
        opened.expect_err("it opens")
    };
    let other = ShareSpec {
        format: PixelFormat::Yuv422,
        ..spec(320, 240)
    };
    assert!(matches!(
        open(Choice::Best, &other),
        DecodeError::Unsupported(_)
    ));
    let missing = Choice::Named("no card has this name".into());
    assert!(matches!(
        open(missing, &spec(320, 240)),
        DecodeError::Card(_)
    ));
    // Bad sides, which the share refuses.
    assert!(matches!(
        open(Choice::Best, &spec(321, 240)),
        DecodeError::Share(_)
    ));
}
