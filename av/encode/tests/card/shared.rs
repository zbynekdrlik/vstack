//! Another program's pictures, through `card_share`.

use std::path::Path;
use std::time::{Duration, Instant};

use card_encode::vulkan::{CardEncoder, EncodeError};
use card_encode::{PixelFormat, Profile, Settings};
use card_share::vulkan::CardPictures;
use card_share::{Picture, ShareReader};

use crate::film::encoding;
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
) -> Option<u64> {
    // SAFETY: the caller's contract.
    unsafe { encoder.encode_shared(pictures, share, p, false) }.expect("encode")
}

/// From another program's drawing to what a player shows, picture by picture.
#[test]
fn another_programs_pictures_become_a_stream() {
    let (gpu, device) = encoding();
    let card = gpu.card(Entry::Ash);
    for (profile, input) in [
        (Profile::H264High, PixelFormat::Yuv422),
        (Profile::H265Main, PixelFormat::Yuv422),
        (Profile::H264High, PixelFormat::Yuv420),
        (Profile::H265Main444, PixelFormat::Yuv444),
        (Profile::H265Main444, PixelFormat::Rgba),
    ] {
        let s = Settings {
            profile,
            input,
            ..SMALL
        };
        let writer = writer(&s, 4);
        let mut share = ShareReader::connect(&writer.name).expect("connect");
        let pictures = CardPictures::open(&card, &mut share).expect("open");
        let (mut encoder, mut packets) = new(&device, s);
        let (mut written, mut which, mut last, mut late) = (Vec::new(), Vec::new(), 0, 0);
        while written.len() < 60 {
            let p = next(&mut share, &pictures, last);
            last = p.number;
            // SAFETY: opened on this device; nobody else acquires the picture.
            let Some(number) = (unsafe { encode(&mut encoder, &pictures, &share, &p) }) else {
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
        println!("{profile:?} from {input:?}: {worst:.1?} dB at worst, {late} came too late");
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
            let none = unsafe { encode(&mut encoder, &pictures, &share, &old) };
            assert_eq!(none, None, "picture {} was drawn over", old.number);
            refused += 1;
            let p = next(&mut share, &pictures, old.number);
            last = p.number;
            // SAFETY: as above.
            if unsafe { encode(&mut encoder, &pictures, &share, &p) }.is_some() {
                which.push(last);
                written.push(take(&mut packets));
            }
        }
        println!("{input:?}: {refused} refused, 10 written");
        assert!(written[0].key && written[9].number == 10);
        compare(&s, &bytes(&written), &which);
    }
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
