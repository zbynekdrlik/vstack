//! Another program's pictures, through `card_share`.

use std::path::Path;
use std::time::{Duration, Instant};

use card_encode::vulkan::{CardEncoder, EncodeError, OwnPicture};
use card_encode::{PixelFormat, Profile, Settings, Use};
use card_share::vulkan::ash::vk;
use card_share::vulkan::CardPictures;
use card_share::{Picture, ShareReader};

use crate::film::{encoding, Canvas, Film};
use crate::gpu::{Entry, LIMIT};
use crate::writer::Writer;
use crate::{bytes, compare, new, take, SMALL};

fn writer(s: &Settings, slots: usize) -> Writer {
    let program = Path::new(env!("CARGO_BIN_EXE_card-encode-test-program"));
    Writer::new(program, s, slots, "number")
}

/// The next finished picture after number `last`.
fn next(share: &mut ShareReader, pictures: &CardPictures, last: u64) -> Picture {
    let end = Instant::now() + LIMIT;
    while Instant::now() < end {
        let p = pictures.newest_finished(share, Duration::from_millis(50));
        if let Some(p) = p.expect("look").filter(|p| p.number > last) {
            return p;
        }
        share.wait(Duration::from_millis(50)).expect("the writer");
    }
    panic!("no picture after {last}");
}

/// # Safety
/// As [`CardEncoder::encode_shared`].
unsafe fn encode(
    encoder: &mut CardEncoder,
    pictures: &CardPictures,
    share: &ShareReader,
    p: &Picture,
    key: bool,
) -> Option<u64> {
    // SAFETY: the caller's contract.
    unsafe { encoder.encode_shared(pictures, share, p, key) }.expect("encode")
}

/// From another program's drawing to what a player shows, picture by picture.
#[test]
fn another_programs_pictures_become_a_stream() {
    let (gpu, device) = encoding();
    let card = gpu.card(Entry::Ash);
    for (profile, input, purpose) in [
        (
            Profile::H264ConstrainedBaseline,
            PixelFormat::Yuv422,
            Use::Live,
        ),
        (Profile::H264High, PixelFormat::Yuv422, Use::Live),
        (Profile::H264High, PixelFormat::Yuv422, Use::Broadcast),
        (Profile::H265Main, PixelFormat::Yuv422, Use::Live),
        (Profile::H264High, PixelFormat::Yuv420, Use::Live),
        (Profile::H265Main444, PixelFormat::Yuv444, Use::Live),
        (Profile::H265Main444, PixelFormat::Rgba, Use::Live),
    ] {
        let s = Settings {
            profile,
            input,
            purpose,
            ..SMALL
        };
        let writer = writer(&s, 4);
        let mut share = ShareReader::connect(&writer.name).expect("connect");
        let pictures = CardPictures::open(&card, &mut share).expect("open");
        let (mut encoder, mut packets) = new(&device, s);
        // on a card that takes them, as NVIDIA's do
        assert_eq!(encoder.has_maps(), purpose == Use::Broadcast);
        let (mut written, mut which, mut last, mut late) = (Vec::new(), Vec::new(), 0, 0);
        while written.len() < 60 {
            let p = next(&mut share, &pictures, last);
            last = p.number;
            // SAFETY: opened on this device; nobody else acquires the picture.
            let Some(number) = (unsafe { encode(&mut encoder, &pictures, &share, &p, false) })
            else {
                late += 1;
                continue;
            };
            let packet = take(&mut packets);
            // the writer's time is its number times 1000, and its picture is the scene's of the number
            assert_eq!(
                (packet.number, packet.grid_ns),
                (number, last as i64 * 1000)
            );
            assert_eq!(number, written.len() as u64 + 1);
            which.push(last);
            written.push(packet);
        }
        let worst = compare(&s, &bytes(&written), &which);
        println!(
            "{profile:?} {purpose:?} from {input:?}: {worst:.1?} dB at worst, {late} came too late"
        );
        assert!(worst.iter().all(|w| *w > 40.0), "{s:?}: {worst:?}");
    }
}

/// With three slots at 60 a second a picture stands for 33 ms at least; here it is asked for after 200.
#[test]
fn a_picture_the_writer_came_round_to_never_gets_into_the_stream() {
    let (gpu, device) = encoding();
    let card = gpu.card(Entry::Ash);
    for input in [PixelFormat::Yuv422, PixelFormat::Rgba] {
        let s = Settings { input, ..SMALL };
        let writer = writer(&s, 3);
        let mut share = ShareReader::connect(&writer.name).expect("connect");
        let pictures = CardPictures::open(&card, &mut share).expect("open");
        let (mut encoder, mut packets) = new(&device, s);
        let (mut written, mut which, mut last, mut refused) = (Vec::new(), Vec::new(), 0, 0);
        while written.len() < 10 {
            let old = next(&mut share, &pictures, last);
            std::thread::sleep(Duration::from_millis(200));
            // SAFETY: opened on this device; nobody else acquires the picture.
            let none = unsafe { encode(&mut encoder, &pictures, &share, &old, true) };
            assert_eq!(none, None, "picture {} was drawn over", old.number);
            refused += 1;
            let p = next(&mut share, &pictures, old.number);
            last = p.number;
            // SAFETY: as above.
            if unsafe { encode(&mut encoder, &pictures, &share, &p, true) }.is_some() {
                which.push(last);
                let packet = take(&mut packets);
                assert!(packet.key, "it was asked for");
                written.push(packet);
            }
        }
        println!("{input:?}: {refused} refused, 10 written");
        assert_eq!(written[9].number, 10);
        compare(&s, &bytes(&written), &which);
    }
}

/// The picture stands when the encoder takes it and is drawn over before the card has read it.
#[test]
fn a_picture_the_writer_came_round_to_during_the_copy_is_refused_too() {
    let (gpu, device) = encoding();
    let card = gpu.card(Entry::Ash);
    let s = Settings {
        input: PixelFormat::Yuv422,
        ..SMALL
    };
    let writer = writer(&s, 3);
    let mut share = ShareReader::connect(&writer.name).expect("connect");
    let pictures = CardPictures::open(&card, &mut share).expect("open");
    let (mut encoder, mut packets) = new(&device, s);
    let mut own = Canvas::new(&gpu, s.input, s.width, s.height);
    own.draw(&Film::new(&gpu, s.input, s.width, s.height), 0);
    own.wait();
    let gate = gpu.timeline();
    let first = OwnPicture {
        planes: &own.planes,
        after: Some((gate, 1)),
    };
    // The copy of this one waits for the gate, and the next one's copy for this one.
    // SAFETY: images of this device in GENERAL, drawn; the thread below opens the gate.
    unsafe { encoder.encode(first, 0, false) }.expect("encode");
    std::thread::scope(|threads| {
        threads.spawn(|| {
            std::thread::sleep(Duration::from_millis(400));
            let open = vk::SemaphoreSignalInfo::default().semaphore(gate).value(1);
            // SAFETY: a live timeline semaphore of this device.
            unsafe { gpu.device.signal_semaphore(&open) }.expect("open the gate");
        });
        let p = next(&mut share, &pictures, 0);
        assert!(share.still_valid(&p));
        // SAFETY: opened on this device; nobody else acquires the picture.
        let none = unsafe { encode(&mut encoder, &pictures, &share, &p, false) };
        assert_eq!(none, None, "picture {} was drawn over", p.number);
    });
    assert_eq!(take(&mut packets).number, 1);
    drop(encoder);
    let end = packets.next_packet(LIMIT);
    assert!(matches!(end, Err(EncodeError::Ended)), "{end:?}");
    // SAFETY: the encoder is gone, so nothing waits for it.
    unsafe { gpu.device.destroy_semaphore(gate, None) };
}

#[test]
fn a_share_of_another_size_or_format_is_refused() {
    let (gpu, device) = encoding();
    let card = gpu.card(Entry::Ash);
    let writer = writer(&SMALL, 3);
    let mut share = ShareReader::connect(&writer.name).expect("connect");
    let pictures = CardPictures::open(&card, &mut share).expect("open");
    let p = next(&mut share, &pictures, 0);
    let wider = Settings {
        width: 682,
        ..SMALL
    };
    let other = Settings {
        input: PixelFormat::Yuv422,
        ..SMALL
    };
    for s in [wider, other] {
        let (mut encoder, _packets) = new(&device, s);
        // SAFETY: refused before anything is done with it.
        let refused = unsafe { encoder.encode_shared(&pictures, &share, &p, false) };
        match refused {
            Err(EncodeError::OtherPicture { width, height, .. }) => {
                assert_eq!((width, height), (SMALL.width, SMALL.height));
            }
            other => panic!("{other:?}"),
        }
    }
}
