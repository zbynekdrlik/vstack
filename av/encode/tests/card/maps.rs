//! A broadcast with the map of the places that may be coarser, and without it.

use card_encode::{FrameRate, PixelFormat, Profile, Settings, Use};

use crate::decode::decode;
use crate::film::{with_and_without_maps, Film};
use crate::{bytes, compare, new, scene, Studio, SMALL};

const PICTURES: u64 = 60;
const S: Settings = Settings {
    width: 1280,
    height: 720,
    frame_rate: FrameRate {
        pictures: 30,
        seconds: 1,
    },
    rate: 12_000_000,
    highest_rate: 12_000_000,
    purpose: Use::Broadcast,
    ..SMALL
};

/// Pictures as a dark stage has them: on the left half faint waves that move, from 27 to 33, and on
/// the right something bright that takes all the bits it can get.
fn stage() -> Vec<Vec<u8>> {
    let mut state = 1u32;
    let mut random = move |below: u32| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state % below
    };
    let (width, height) = (S.width, S.height);
    let picture = |t: u64| {
        let mut sample = |n| match (n % width, n / width) {
            (x, y) if x < width / 2 => {
                let wave = ((x as f32 + 3.0 * t as f32) / 9.0).sin() * (y as f32 / 7.0).sin();
                (30.0 + 3.0 * wave) as u32
            }
            (x, y) => 90 + (x + y) % 64 + random(30),
        };
        (0..width * height).map(|n| sample(n) as u8).collect()
    };
    (0..PICTURES).map(picture).collect()
}

/// Both halves of the brightness of the pictures after the first second, in dB.
fn halves(pictures: &[Vec<u8>], stream: &[u8]) -> [f64; 2] {
    let size = (S.width as usize, S.height as usize);
    let shown = decode(S.profile.codec(), false, size, stream);
    assert_eq!(shown.len(), pictures.len());
    let half = |picture: &[u8], right: usize| -> Vec<u8> {
        let rows = picture.chunks(size.0 / 2).skip(right).step_by(2);
        rows.flatten().copied().collect()
    };
    [0, 1].map(|right| {
        let each = shown.iter().zip(pictures).skip(PICTURES as usize / 2);
        let (shown, want): (Vec<_>, Vec<_>) = each
            .map(|([y, ..], want)| (half(y, right), half(want, right)))
            .unzip();
        scene::psnr(&shown.concat(), &want.concat())
    })
}

#[test]
fn a_dark_flat_place_looks_better_with_a_map_at_the_same_rate() {
    let (gpu, plain, mapped) = with_and_without_maps();
    let mapped = mapped.expect("a card that takes maps");
    let pictures = stage();
    let colour = vec![128; (S.width * S.height / 2) as usize];
    let [without, with] = [(plain, false), (mapped, true)].map(|(device, maps)| {
        let (mut encoder, mut packets) = new(&device, S);
        assert_eq!(encoder.has_maps(), maps);
        let planes = (pictures.iter()).map(|y| vec![y.clone(), colour.clone()]);
        let mut studio = Studio::with(&gpu, &S, Film::of_pictures(&gpu, planes));
        let stream = bytes(&studio.encode_many(&mut encoder, &mut packets, PICTURES));
        (halves(&pictures, &stream), stream.len() as f64)
    });
    println!("dark and bright, and bytes: {without:?} without a map, {with:?} with it");
    let [dark, bright] = [0, 1].map(|n| with.0[n] - without.0[n]);
    assert!(dark > 2.0, "{dark:.2} dB better");
    assert!(bright > -0.5, "{bright:.2} dB, which pays for it");
    assert!((with.1 / without.1 - 1.0).abs() < 0.02, "the rate");
}

#[test]
fn every_picture_that_can_have_a_map_is_shown_as_it_was() {
    use PixelFormat::{Yuv420, Yuv422, Yuv444};
    let (gpu, _, mapped) = with_and_without_maps();
    let mapped = mapped.expect("a card that takes maps");
    for (profile, input) in [
        (Profile::H264ConstrainedBaseline, Yuv420),
        (Profile::H264High, Yuv422),
        (Profile::H264High444, Yuv444),
        (Profile::H264High444, Yuv422),
    ] {
        let s = Settings {
            profile,
            input,
            purpose: Use::Broadcast,
            ..SMALL
        };
        let (mut encoder, mut packets) = new(&mapped, s);
        assert!(encoder.has_maps(), "{s:?}");
        let mut studio = Studio::new(&gpu, &s);
        let written = studio.encode_many(&mut encoder, &mut packets, scene::LENGTH);
        let which: Vec<_> = (0..scene::LENGTH).collect();
        let worst = compare(&s, &bytes(&written), &which);
        println!("{profile:?} from {input:?}: {worst:.1?} dB at worst");
        assert!(worst.iter().all(|plane| *plane > 40.0), "{s:?}");
    }
}
