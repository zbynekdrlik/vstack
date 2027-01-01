//! Sources as textures, drawn on the card that the tests find, in CI the software one.

use crate::{FIELD, Ground, Shown};
use gpu_card::{Card, wgpu};
use ndi_in::gpu_card;
use ndi_in::{Line, Live, LiveError, Receiver, Seen, Size};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

const CAMERA: &str = "CAM1 (usb)";
/// Long enough for a computer that does ten other things.
const LONG: Duration = Duration::from_secs(20);

fn card() -> Card {
    Card::with(wgpu::Features::empty()).expect("a card")
}

/// Waits for this, and not for ever.
fn wait(what: &str, mut is_so: impl FnMut() -> bool) {
    let end = Instant::now() + LONG;
    while !is_so() {
        assert!(Instant::now() < end, "never: {what}");
        sleep(Duration::from_millis(1));
    }
}

/// Looks until it finds this.
fn until(live: &mut Live, seen: Seen) {
    wait(&format!("{seen:?}"), || live.look().unwrap() == seen);
}

/// Looks until something is wrong.
fn until_wrong(live: &mut Live) -> LiveError {
    let mut wrong = None;
    wait("an error", || {
        wrong = live.look().err();
        wrong.is_some()
    });
    wrong.unwrap()
}

/// From now on the thread is held while it asks NDI for a picture. Nothing waits for the next look, and the
/// thread will ask once more after this.
fn hold(ground: &Ground, live: &mut Live) {
    ground.hold(true);
    live.look().unwrap();
    wait("the thread asks", || ground.held() == 1);
    live.look().unwrap();
}

/// The points of a texture, row after row.
fn points(card: &Card, texture: &wgpu::Texture) -> Vec<u8> {
    let row = (texture.width() * 4).next_multiple_of(256);
    let buffer = card.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * texture.height()),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = card.device.create_command_encoder(&Default::default());
    let to = wgpu::TexelCopyBufferInfo {
        buffer: &buffer,
        layout: wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row),
            rows_per_image: None,
        },
    };
    encoder.copy_texture_to_buffer(texture.as_image_copy(), to, texture.size());
    card.submit(encoder).unwrap();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, Result::unwrap);
    card.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let all = buffer.slice(..).get_mapped_range().unwrap().to_vec();
    let rows = all.chunks(row as usize);
    rows.flat_map(|row| &row[..texture.width() as usize * 4])
        .copied()
        .collect()
}

#[test]
fn a_source_is_a_texture_through_its_ends() {
    let ground = Ground::new();
    let card = card();
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    assert_eq!(live.name(), CAMERA);
    assert!(live.newest().is_none());
    until(&mut live, Seen::Nothing);

    ground.show(CAMERA, Some(&Shown::plain([2, 1], [10, 20, 30, 255])));
    until(&mut live, Seen::New);
    let first = live.newest().unwrap();
    assert_eq!(points(&card, &first), [10, 20, 30, 255].repeat(2));
    until(&mut live, Seen::Same);
    assert_eq!(live.newest(), Some(first.clone()));

    ground.show(CAMERA, None);
    until(&mut live, Seen::Nothing);
    assert_eq!(live.newest(), Some(first), "the last one stays");
    ground.show(CAMERA, Some(&Shown::plain([6, 4], [50, 60, 70, 255])));
    until(&mut live, Seen::New);
    let other = live.newest().unwrap();
    assert_eq!([other.width(), other.height()], [6, 4]);
    assert_eq!(points(&card, &other), [50, 60, 70, 255].repeat(24));
    ground.show(CAMERA, None);
}

/// The processor and the card make the same colours, of every form, and of a size that fills no word.
#[test]
fn the_colours_are_those_of_the_line() {
    let ground = Ground::new();
    let card = card();
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    let mut line = Line::open(&ground.ndi, CAMERA, Size::Whole).unwrap();
    let size = [254, 67];
    let noise = (0u32..).map(|at| (at.wrapping_mul(2_654_435_761) >> 24) as u8);
    let noise: Vec<u8> = noise.take(size[0] * size[1] * 4 + size[1] * 8).collect();
    for (points_as, stride, halves) in [
        (b"UYVY", size[0] * 2 + 6, 2),
        (b"RGBA", size[0] * 4 + 8, 2),
        // A smaller one after a larger one.
        (b"UYVA", size[0] * 2, 3),
        (b"RGBX", size[0] * 4, 2),
        (b"BGRA", size[0] * 4 + 4, 2),
        (b"BGRX", size[0] * 4 + 8, 2),
    ] {
        let data = &noise[..stride * size[1] * halves / 2];
        ground.show(CAMERA, Some(&Shown::new(points_as, size, stride, data)));
        until(&mut live, Seen::New);
        let drawn = points(&card, &live.newest().unwrap());
        let straight = line.ask().unwrap().unwrap().rgba();
        assert_eq!(drawn.len(), straight.len());
        let points = drawn
            .as_chunks::<4>()
            .0
            .iter()
            .zip(straight.as_chunks::<4>().0);
        for (at, (drawn, straight)) in points.enumerate() {
            let covers = f32::from(straight[3]) / 255.0;
            let multiplied = straight.map(|of| (f32::from(of) * covers).round() as u8);
            let expected = [multiplied[0], multiplied[1], multiplied[2], straight[3]];
            // The line has rounded before the two are multiplied.
            let far = drawn.iter().zip(expected).map(|(a, b)| a.abs_diff(b)).max();
            let form = String::from_utf8_lossy(points_as);
            assert!(
                far <= Some(1),
                "{form}, point {at}: {drawn:?} for {straight:?}"
            );
        }
    }
    ground.show(CAMERA, None);
}

#[test]
fn nobody_waits_for_a_slow_network() {
    let ground = Ground::new();
    let card = card();
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [1, 1, 1, 255])));
    until(&mut live, Seen::New);
    until(&mut live, Seen::Same);
    let old = live.newest();
    hold(&ground, &mut live);
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [2, 2, 2, 255])));
    let begin = Instant::now();
    for _ in 0..100 {
        assert_eq!(live.look().unwrap(), Seen::Waiting);
        assert_eq!(live.newest(), old, "the old one is there meanwhile");
    }
    let took = begin.elapsed();
    assert!(
        took < Duration::from_secs(5),
        "{took:?} while NDI is held for 20 s"
    );
    ground.hold(false);
    until(&mut live, Seen::New);
    assert_eq!(
        points(&card, &live.newest().unwrap()),
        [2, 2, 2, 255].repeat(2)
    );

    // Nor does anybody wait for the end of a receiver.
    until(&mut live, Seen::Same);
    ground.hold(true);
    let begin = Instant::now();
    drop(live);
    let took = begin.elapsed();
    assert!(
        took < Duration::from_secs(5),
        "{took:?} while NDI is held for 20 s"
    );
    ground.hold(false);
    ground.show(CAMERA, None);
}

/// Or a program could end while a thread still lets go of its card, and fall over.
#[test]
fn the_end_waits_for_everything_that_was_received() {
    let ground = Ground::new();
    let card = card();
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [1, 1, 1, 255])));
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut lives = [(); 3].map(|()| receiver.follow(CAMERA).unwrap());
    lives.iter_mut().for_each(|live| until(live, Seen::New));
    let [first, second, mut kept] = lives;
    let last = kept.newest();
    // One that is dropped ends, long before the whole receiver does.
    assert_eq!(ground.receivers(), 3);
    drop(first);
    wait("its end", || ground.receivers() == 2);
    ground.hold(true);
    drop(second);
    let is_held = AtomicBool::new(true);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            sleep(Duration::from_millis(200));
            is_held.store(false, Ordering::SeqCst);
            ground.hold(false);
        });
        drop(receiver);
        assert!(!is_held.load(Ordering::SeqCst), "it has not waited");
    });
    assert_eq!(ground.receivers(), 0);
    // What is left of it says so, and its last picture is still good.
    let why = until_wrong(&mut kept);
    assert!(matches!(why, LiveError::Over(_)), "{why}");
    assert!(why.to_string().contains(CAMERA), "{why}");
    assert_eq!(kept.newest(), last);
    assert_eq!(points(&card, &last.unwrap()), [1, 1, 1, 255].repeat(2));
    ground.show(CAMERA, None);
}

#[test]
fn a_picture_that_is_drawn_is_not_written_again() {
    let ground = Ground::new();
    let card = card();
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    let mut textures = Vec::new();
    let mut before = None;
    for number in 1..=40 {
        let shown = Shown::plain([2, 1], [number, 0, 0, 255]);
        ground.show(CAMERA, Some(&shown));
        until(&mut live, Seen::New);
        // Nobody has asked for it, so what was given is still good.
        if let Some((number, texture)) = &before {
            assert_eq!(points(&card, texture)[0], *number);
        }
        // Now and then one is never drawn.
        if number % 5 == 0 {
            continue;
        }
        let texture = live.newest().unwrap();
        assert_eq!(points(&card, &texture)[0], number);
        if !textures.contains(&texture) {
            textures.push(texture.clone());
        }
        before = Some((number, texture));
    }
    assert!(textures.len() <= 4, "{} textures", textures.len());
    ground.show(CAMERA, None);
}

#[test]
fn a_new_picture_that_nobody_has_looked_at_stays_new() {
    let ground = Ground::new();
    let card = card();
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    until(&mut live, Seen::Nothing);
    until(&mut live, Seen::Nothing);
    hold(&ground, &mut live);
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [9, 9, 9, 255])));
    let before = ground.calls();
    ground.hold(false);
    // It makes two, and the other one is the same.
    wait("the thread asks", || ground.calls() > before);
    sleep(Duration::from_millis(100));
    assert_eq!(live.look().unwrap(), Seen::New);
    assert!(live.newest().is_some());
    ground.show(CAMERA, None);
}

#[test]
fn what_is_wrong_is_said_at_the_look() {
    let ground = Ground::new();
    let card = card();
    let mut receiver = Receiver::new(&card, &ground.ndi);
    for name in ["", "a\0b"] {
        let refused = receiver.follow(name).err().unwrap();
        assert!(
            refused.to_string().contains("cannot be the name"),
            "{refused}"
        );
    }

    let mut live = receiver.follow("NOBODY").unwrap();
    for _ in 0..2 {
        // It is tried again, and not all the time.
        let begin = Instant::now();
        let why = until_wrong(&mut live);
        assert!(
            why.to_string().contains("\"NOBODY\" cannot be received"),
            "{why}"
        );
        while live.look().is_ok() && begin.elapsed() < Duration::from_millis(500) {
            sleep(Duration::from_millis(1));
        }
        let waited = begin.elapsed();
        assert!(
            waited >= Duration::from_millis(500),
            "the next one after {waited:?}"
        );
    }

    let mut live = receiver.follow(CAMERA).unwrap();
    let field = Shown {
        kind: FIELD,
        ..Shown::plain([2, 2], [0, 0, 0, 255])
    };
    ground.show(CAMERA, Some(&field));
    assert!(matches!(until_wrong(&mut live), LiveError::Line(_)));
    ground.show(CAMERA, Some(&Shown::plain([2, 2], [0, 0, 0, 255])));
    wait("a picture", || matches!(live.look(), Ok(Seen::New)));
    ground.show(CAMERA, None);
}

/// A picture that is too wide for the card.
fn large(card: &Card) -> Shown {
    let most = card.device.limits().max_texture_dimension_2d as usize;
    Shown::plain([most + 2, 2], [0, 0, 0, 255])
}

/// Also when nobody looks at the moment at which the picture comes, and it is the only one.
#[test]
fn an_error_is_said_as_long_as_it_lasts() {
    let ground = Ground::new();
    let card = card();
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    until(&mut live, Seen::Nothing);
    hold(&ground, &mut live);
    let large = large(&card);
    ground.show(CAMERA, Some(&large));
    ground.hold(false);
    sleep(Duration::from_millis(100));
    let size = format!("{} x 2", large.size[0]);
    for _ in 0..3 {
        wait("an error", || match live.look() {
            Ok(seen) => {
                assert_eq!(seen, Seen::Waiting);
                false
            }
            Err(why) => {
                assert!(matches!(why, LiveError::Large { .. }), "{why}");
                assert!(why.to_string().contains(&size), "{why}");
                true
            }
        });
    }
    // Its last picture is no better now, but that the source has gone is what counts.
    ground.show(CAMERA, None);
    wait("its end", || matches!(live.look(), Ok(Seen::Nothing)));
    for _ in 0..20 {
        let seen = live.look();
        assert!(
            matches!(seen, Ok(Seen::Nothing | Seen::Waiting)),
            "{seen:?}"
        );
        sleep(Duration::from_millis(1));
    }
}

#[test]
fn an_error_does_not_hide_the_picture_before_it() {
    let ground = Ground::new();
    let card = card();
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    until(&mut live, Seen::Nothing);
    hold(&ground, &mut live);
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [7, 7, 7, 255])));
    let before = ground.calls();
    ground.let_one_go();
    wait("the thread asks again", || ground.calls() > before);
    ground.show(CAMERA, Some(&large(&card)));
    ground.hold(false);
    sleep(Duration::from_millis(100));
    assert_eq!(live.look().unwrap(), Seen::New);
    let texture = live.newest().unwrap();
    assert_eq!(points(&card, &texture), [7, 7, 7, 255].repeat(2));
    assert!(matches!(until_wrong(&mut live), LiveError::Large { .. }));
    assert_eq!(live.newest(), Some(texture));
    ground.show(CAMERA, None);
}

/// A program can listen to the errors of the card, and then none of them ends the thread.
#[test]
fn what_the_card_refuses_once_is_made_anew() {
    let ground = Ground::new();
    let card = card();
    card.device.on_uncaptured_error(std::sync::Arc::new(|_| {}));
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [1, 1, 1, 255])));
    until(&mut live, Seen::New);
    live.newest().unwrap().destroy();
    // The next one is given, so that the broken one is free to be used again.
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [2, 2, 2, 255])));
    until(&mut live, Seen::New);
    live.newest();
    hold(&ground, &mut live);
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [3, 3, 3, 255])));
    // Once alone, because what goes well after it is all that is known then.
    let before = ground.calls();
    ground.let_one_go();
    wait("the thread asks again", || ground.calls() > before);
    let why = live.look().err();
    assert!(matches!(why, Some(LiveError::Refused { .. })), "{why:?}");
    ground.hold(false);
    until(&mut live, Seen::New);
    assert_eq!(points(&card, &live.newest().unwrap())[..4], [3, 3, 3, 255]);
    ground.show(CAMERA, None);
}

/// A driver that starts anew, or a computer that was asleep.
#[test]
fn a_card_that_is_lost_is_an_error_at_the_look() {
    let ground = Ground::new();
    let card = card();
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [1, 1, 1, 255])));
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    until(&mut live, Seen::New);
    card.device.destroy();
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [2, 2, 2, 255])));
    for _ in 0..2 {
        let why = until_wrong(&mut live);
        assert!(matches!(why, LiveError::Refused { .. }), "{why:?}");
        let text = why.to_string();
        assert!(text.contains(CAMERA) && text.contains(&card.name), "{text}");
    }
    ground.show(CAMERA, None);
}

#[test]
fn a_thread_that_has_fallen_over_is_an_error_at_every_look() {
    let ground = Ground::new();
    let card = card();
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [1, 1, 1, 255])));
    let mut receiver = Receiver::new(&card, &ground.ndi);
    let mut live = receiver.follow(CAMERA).unwrap();
    until(&mut live, Seen::New);
    // A program that does this breaks what the thread will draw into.
    live.newest().unwrap().destroy();
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [2, 2, 2, 255])));
    until(&mut live, Seen::New);
    live.newest();
    ground.show(CAMERA, Some(&Shown::plain([2, 1], [3, 3, 3, 255])));
    for _ in 0..2 {
        let why = until_wrong(&mut live);
        assert!(matches!(why, LiveError::Fallen { .. }), "{why:?}");
        let text = why.to_string();
        assert!(
            text.contains(CAMERA) && text.contains("destroyed"),
            "{text}"
        );
    }
    // The others go on, and it can be followed anew.
    let mut live = receiver.follow(CAMERA).unwrap();
    until(&mut live, Seen::New);
    ground.show(CAMERA, None);
}
