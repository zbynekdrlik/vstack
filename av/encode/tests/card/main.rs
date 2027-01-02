//! Streams written on a real card, decoded and compared with the pictures that went in. Every test
//! needs a card that encodes, and ffmpeg, and fails without them. CI has no card and does not run
//! them; `.claude/rules/card-encode.md` says how to.
#![cfg(target_os = "linux")]

mod computed;
mod decode;
mod film;
#[path = "../../../share/tests/card/gpu.rs"]
mod gpu;
mod maps;
mod scene;
#[path = "../../../compute/tests/it/shader.rs"]
mod shader;
mod shared;
#[path = "../stream/mod.rs"]
mod stream;
mod writer;

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use card_encode::vulkan::{
    CardEncoder, EncodeDevice, EncodeError, OwnPicture, Packet, Packets, MAX_WAITING,
};
use card_encode::{FrameRate, PixelFormat, Profile, Settings, SettingsError, Use};
use card_share::vulkan::ash::vk::{self, Handle};
use decode::decode;
use film::{encoding, encoding_gpu, Canvas, Film};
use gpu::{Gpu, LIMIT};
use stream::{baseline_tools, key_picture, Pps};

/// Small enough to look at every byte of many pictures, and no side is a multiple of 16.
const SMALL: Settings = Settings {
    profile: Profile::H264High,
    input: PixelFormat::Yuv420,
    width: 680,
    height: 362,
    frame_rate: FrameRate {
        pictures: 60,
        seconds: 1,
    },
    rate: 20_000_000,
    highest_rate: 20_000_000,
    purpose: Use::Live,
};

fn new(device: &EncodeDevice, settings: Settings) -> (CardEncoder, Packets) {
    CardEncoder::new(device, settings).unwrap_or_else(|e| panic!("{settings:?}: {e}"))
}

fn take(packets: &mut Packets) -> Packet {
    let packet = packets.next_packet(LIMIT).expect("a packet");
    packet.expect("in time")
}

fn drain(packets: &mut Packets, count: u64) -> Vec<Packet> {
    (0..count).map(|_| take(packets)).collect()
}

/// Draws the scene and encodes it.
struct Studio<'a> {
    film: Film,
    canvases: Vec<Canvas<'a>>,
    /// When each canvas can be drawn over.
    read: Vec<u64>,
    /// The pictures so far.
    count: u64,
}

impl<'a> Studio<'a> {
    fn new(gpu: &'a Gpu, s: &Settings) -> Self {
        Self::with(gpu, s, Film::new(gpu, s.input, s.width, s.height))
    }

    fn with(gpu: &'a Gpu, s: &Settings, film: Film) -> Self {
        let canvas = |_| Canvas::new(gpu, s.input, s.width, s.height);
        Self {
            film,
            canvases: (0..3).map(canvas).collect(),
            read: vec![0; 3],
            count: 0,
        }
    }

    /// The scene's next picture, the first is 0. The card waits for the drawing, not the CPU.
    fn encode(&mut self, e: &mut CardEncoder, key: bool) -> Result<u64, EncodeError> {
        let turn = self.count as usize % self.canvases.len();
        assert!(e.wait_read(self.read[turn], LIMIT)?, "the card");
        let canvas = &mut self.canvases[turn];
        canvas.draw(&self.film, self.count);
        let picture = OwnPicture {
            planes: &canvas.planes,
            after: Some((canvas.drawn, canvas.value)),
        };
        let grid_ns = self.count as i64 * 1000;
        // SAFETY: images of this device in GENERAL, of the copy queue's family, drawn over only
        // after they were read; the drawing is submitted.
        let done = unsafe { e.encode(picture, grid_ns, key) }?;
        self.read[turn] = done.read;
        self.count += 1;
        Ok(done.number)
    }

    fn encode_many(
        &mut self,
        e: &mut CardEncoder,
        packets: &mut Packets,
        count: u64,
    ) -> Vec<Packet> {
        let one = |_| {
            self.encode(e, false).expect("encode");
            take(packets)
        };
        (0..count).map(one).collect()
    }
}

fn bytes(packets: &[Packet]) -> Vec<u8> {
    packets.iter().flat_map(|p| p.data.clone()).collect()
}

/// Decode the stream and hold each picture against the scene's picture in `which`, and against the
/// one after it. Gives the worst of each plane, in dB.
fn compare(s: &Settings, stream: &[u8], which: &[u64]) -> [f64; 3] {
    let size = (s.width as usize, s.height as usize);
    let is_444 = s.profile.is_444();
    let got = decode(s.profile.codec(), is_444, size, stream);
    assert_eq!(got.len(), which.len(), "{s:?}");
    let mut worst = [f64::MAX; 3];
    for (planes, n) in got.iter().zip(which) {
        let near = |n| {
            let want = scene::shown(s.input, is_444, size.0, size.1, n);
            [0, 1, 2].map(|i| scene::psnr(&planes[i], &want[i]))
        };
        let (this, other) = (near(*n), near(n + 1));
        assert!(this[0] > other[0] + 5.0, "picture {n}: {this:?} {other:?}");
        for (w, t) in worst.iter_mut().zip(this) {
            *w = w.min(t);
        }
    }
    worst
}

/// The table in the crate's documentation, on the card.
#[test]
fn every_profile_shows_the_pictures_that_went_in() {
    use PixelFormat::{Rgba, Yuv420, Yuv422, Yuv444};
    let (gpu, device) = encoding();
    for (profile, idc, inputs) in [
        (Profile::H264ConstrainedBaseline, 66, [Yuv420, Yuv422, Rgba]),
        (Profile::H264High, 100, [Yuv420, Yuv422, Rgba]),
        (Profile::H265Main, 1, [Yuv420, Yuv422, Rgba]),
        (Profile::H264High444, 244, [Yuv444, Yuv422, Rgba]),
        (Profile::H265Main444, 4, [Yuv444, Yuv422, Rgba]),
    ] {
        for (i, input) in inputs.into_iter().enumerate() {
            // a 4:4:4 stream of a 4:2:2 picture is a camera's recording
            let recorded = profile.is_444() && i == 1 || i == 0 && !profile.is_444();
            let s = Settings {
                profile,
                input,
                purpose: if recorded { Use::Record } else { Use::Live },
                ..SMALL
            };
            let (mut encoder, mut packets) = new(&device, s);
            let mut studio = Studio::new(&gpu, &s);
            let written = studio.encode_many(&mut encoder, &mut packets, scene::LENGTH);
            for (n, p) in written.iter().enumerate() {
                let is = (p.number, p.grid_ns, p.key);
                assert_eq!(is, (n as u64 + 1, n as i64 * 1000, n == 0));
                let sps = key_picture(profile.codec(), &p.data);
                assert_eq!(sps.map(|s| s.profile), (n == 0).then_some(idc));
            }
            let which: Vec<_> = (0..scene::LENGTH).collect();
            let [y, cb, cr] = compare(&s, &bytes(&written), &which);
            println!(
                "{profile:?} from {input:?}, {:?}: Y {y:.1} Cb {cb:.1} Cr {cr:.1} dB at worst",
                s.purpose
            );
            assert!(y > 40.0 && cb > 40.0 && cr > 40.0, "{s:?}");
        }
    }
}

/// A phone's decoder takes the stream by what its header says, and gets nothing the profile forbids.
#[test]
fn constrained_baseline_says_so_and_uses_nothing_more() {
    let (gpu, device) = encoding();
    for purpose in [Use::Live, Use::Broadcast, Use::Record] {
        let s = Settings {
            profile: Profile::H264ConstrainedBaseline,
            input: PixelFormat::Yuv422,
            rate: 6_000_000,
            purpose,
            ..SMALL
        };
        let (mut encoder, mut packets) = new(&device, s);
        let mut studio = Studio::new(&gpu, &s);
        let mut written = Vec::new();
        for n in 0..100 {
            if n == 60 {
                encoder.set_rate(3_000_000).expect("a lower rate");
            }
            studio
                .encode(&mut encoder, [30, 90].contains(&n))
                .expect("encode");
            written.push(take(&mut packets));
        }
        let keys: Vec<_> = written.iter().filter(|p| p.key).map(|p| p.number).collect();
        assert_eq!(keys, [1, 31, 91]);
        for p in &written {
            let tools = baseline_tools(&p.data);
            let sps = key_picture(s.profile.codec(), &p.data);
            if !p.key {
                assert_eq!((sps, tools.pictures.len()), (None, 0));
                assert!(!tools.slices.is_empty() && tools.slices.iter().all(|s| *s == 0));
                continue;
            }
            let sps = sps.expect("a parameter set");
            // sets 0 and 1, no other: `42c0` in WebRTC's profile-level-id
            assert_eq!((sps.profile, sps.constraints), (66, 0xc0));
            let nothing_more = Pps {
                cabac: false,
                weighted: false,
                redundant_pictures: false,
                transform_8x8: None,
            };
            assert_eq!(tools.pictures, [nothing_more]);
            assert!(tools.slices.iter().all(|s| *s == 2), "{:?}", tools.slices);
            println!("{purpose:?}: {sps:x?}, references {:?}", tools.references);
            if purpose == Use::Live {
                assert_eq!(tools.references, [1]);
            }
        }
        let which: Vec<_> = (90..100).collect();
        let worst = compare(&s, &bytes(&written[90..]), &which);
        assert!(worst.iter().all(|w| *w > 40.0), "{purpose:?}: {worst:?}");
    }
}

/// Baseline allows less at the same level: 50 Mbit/s at 4.1, where High has 62.5.
#[test]
fn the_level_fits_the_rate_of_the_profile() {
    let (gpu, device) = encoding();
    for (profile, level) in [
        (Profile::H264High, 41),
        (Profile::H264ConstrainedBaseline, 50),
    ] {
        let s = Settings {
            profile,
            rate: 60_000_000,
            highest_rate: 60_000_000,
            ..SMALL
        };
        let (mut encoder, mut packets) = new(&device, s);
        let written = Studio::new(&gpu, &s).encode_many(&mut encoder, &mut packets, 1);
        let sps = key_picture(profile.codec(), &written[0].data);
        assert_eq!(sps.map(|s| s.level), Some(level), "{profile:?}");
    }
}

/// A broadcast has more references than a live stream, and whoever plays the one plays the other.
#[test]
fn a_broadcast_has_the_level_of_a_live_stream() {
    let (gpu, device) = encoding();
    for (width, height, pictures, level) in [(1920, 1080, 60, 42), (3840, 2160, 30, 51)] {
        let film = || Film::still(&gpu, SMALL.input, width, height);
        for purpose in [Use::Live, Use::Broadcast] {
            let s = Settings {
                width,
                height,
                frame_rate: FrameRate {
                    pictures,
                    seconds: 1,
                },
                purpose,
                ..SMALL
            };
            let (mut encoder, mut packets) = new(&device, s);
            let written = Studio::with(&gpu, &s, film()).encode_many(&mut encoder, &mut packets, 1);
            let sps = key_picture(s.profile.codec(), &written[0].data);
            assert_eq!(
                sps.map(|s| s.level),
                Some(level),
                "{purpose:?} {width}x{height}"
            );
        }
    }
}

/// The narrowest and the widest good ones above a multiple of 64, and sides that are odd.
#[test]
fn a_444_stream_has_its_colour_in_place_at_the_widths_that_are_let_through() {
    let (gpu, device) = encoding();
    for profile in [Profile::H264High444, Profile::H265Main444] {
        for (width, height) in [(289, 145), (290, 146), (319, 159), (320, 160), (1920, 1080)] {
            let s = Settings {
                profile,
                input: PixelFormat::Yuv444,
                width,
                height,
                ..SMALL
            };
            let (mut encoder, mut packets) = new(&device, s);
            let written = Studio::new(&gpu, &s).encode_many(&mut encoder, &mut packets, 1);
            let worst = compare(&s, &bytes(&written), &[0]);
            println!("{profile:?} {width}x{height}: {worst:.1?} dB");
            assert!(worst.iter().all(|w| *w > 40.0), "{s:?}: {worst:?}");
        }
    }
}

/// The scene is too smooth to tell a mean from every second row.
#[test]
fn two_rows_of_colour_become_their_mean() {
    let (gpu, device) = encoding();
    let s = Settings {
        input: PixelFormat::Yuv422,
        width: 640,
        height: 360,
        ..SMALL
    };
    let (mut encoder, mut packets) = new(&device, s);
    let mut studio = Studio::new(&gpu, &s);
    studio.film = Film::striped(&gpu, s.width, s.height);
    let written = studio.encode_many(&mut encoder, &mut packets, 3);
    let got = decode(s.profile.codec(), false, (640, 360), &bytes(&written));
    assert_eq!(got.len(), 3);
    for [_, cb, cr] in &got {
        let far = cb.iter().chain(cr).map(|c| c.abs_diff(120)).max();
        assert!(far <= Some(2), "{far:?} from the mean");
    }
}

/// The colour of a camera, each sample another than its neighbours. In 4:2:0 all of it would be 120,
/// and a filter in width would give 110 and 130: a mean of 20 and of 10 off. A single sample can be
/// far off, because no picture is harder for an encoder: 30 for H.264 and 11 for H.265 on an RTX 5050,
/// with a mean of 2.1 and 0.3.
#[test]
fn a_444_stream_keeps_every_sample_of_a_422_picture() {
    let (gpu, device) = encoding();
    for profile in [Profile::H264High444, Profile::H265Main444] {
        let s = Settings {
            profile,
            input: PixelFormat::Yuv422,
            width: 640,
            height: 361,
            rate: 100_000_000,
            highest_rate: 100_000_000,
            purpose: Use::Record,
            ..SMALL
        };
        let (mut encoder, mut packets) = new(&device, s);
        let mut studio = Studio::new(&gpu, &s);
        studio.film = Film::chequered(&gpu, s.width, s.height);
        let written = studio.encode_many(&mut encoder, &mut packets, 3);
        let got = decode(profile.codec(), true, (640, 361), &bytes(&written));
        assert_eq!(got.len(), 3);
        for colour in got.iter().flat_map(|[_, cb, cr]| [cb, cr]) {
            let sample = |at: usize| [100, 140][(at / 640 + at % 640 / 2) % 2];
            let off = |(at, c): (usize, &u8)| u64::from(c.abs_diff(sample(at)));
            let mean = colour.iter().enumerate().map(off).sum::<u64>() as f64 / colour.len() as f64;
            println!("{profile:?}: a sample is {mean:.2} off in the mean");
            assert!(mean < 4.0, "{profile:?}: {mean}");
        }
    }
}

#[test]
fn nobody_there_for_the_packets_is_an_error() {
    let (gpu, device) = encoding();
    let (mut encoder, packets) = new(&device, SMALL);
    let mut studio = Studio::new(&gpu, &SMALL);
    studio.encode(&mut encoder, false).expect("encode");
    drop(packets);
    let gone = studio.encode(&mut encoder, false);
    assert!(matches!(gone, Err(EncodeError::NobodyTakes)), "{gone:?}");
}

/// The packets' receiver goes while a picture is on its way in. The caller learns no time at which
/// its images are read, so they have to be when the error comes.
#[test]
fn after_an_error_the_images_are_free() {
    let (gpu, device) = encoding();
    let (mut encoder, packets) = new(&device, SMALL);
    let mut canvas = Canvas::new(&gpu, SMALL.input, SMALL.width, SMALL.height);
    let film = Film::new(&gpu, SMALL.input, SMALL.width, SMALL.height);
    canvas.draw(&film, 0);
    canvas.wait();
    let gate = gpu.timeline();
    let picture = |opened| OwnPicture {
        planes: &canvas.planes,
        after: Some((gate, opened)),
    };
    let open = |value| {
        let info = vk::SemaphoreSignalInfo::default()
            .semaphore(gate)
            .value(value);
        // SAFETY: a live timeline semaphore of this device.
        unsafe { gpu.device.signal_semaphore(&info) }.expect("open the gate");
    };
    // SAFETY: images of this device in GENERAL, drawn once; the thread below opens the gate.
    let mut encode = |opened| unsafe { encoder.encode(picture(opened), 0, false) };
    encode(1).expect("encode");
    let second = encode(1).expect("encode");
    let gone = std::thread::scope(|threads| {
        threads.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            // the third one waits by now for the first to be encoded
            drop(packets);
            open(1);
            std::thread::sleep(Duration::from_millis(400));
            open(2);
        });
        encode(2)
    });
    assert!(matches!(gone, Err(EncodeError::NobodyTakes)), "{gone:?}");
    let read = encoder.wait_read(second.read + 1, Duration::ZERO);
    assert!(read.expect("wait"), "the third one's images are still read");
    drop(encoder);
    // SAFETY: the encoder is gone, so nothing waits for it.
    unsafe { gpu.device.destroy_semaphore(gate, None) };
}

#[test]
fn a_key_picture_comes_when_it_is_asked_for_and_not_otherwise() {
    let (gpu, device) = encoding();
    for profile in [
        Profile::H264ConstrainedBaseline,
        Profile::H264High,
        Profile::H265Main,
    ] {
        let s = Settings { profile, ..SMALL };
        let (mut encoder, mut packets) = new(&device, s);
        let mut studio = Studio::new(&gpu, &s);
        let mut written = Vec::new();
        for n in 0..200 {
            studio
                .encode(&mut encoder, [30, 31, 170].contains(&n))
                .expect("encode");
            written.push(take(&mut packets));
        }
        let keys: Vec<_> = written.iter().filter(|p| p.key).map(|p| p.number).collect();
        assert_eq!(keys, [1, 31, 32, 171]);
        for p in &written {
            // a decoder can start at each of them
            let sets = key_picture(profile.codec(), &p.data);
            assert_eq!(sets.is_some(), p.key, "{}", p.number);
        }
        let which: Vec<_> = (170..200).collect();
        let [y, ..] = compare(&s, &bytes(&written[170..]), &which);
        assert!(y > 40.0, "from the third key picture on: {y}");
    }
}

#[test]
fn a_recording_has_a_key_picture_every_two_seconds() {
    let (gpu, device) = encoding();
    let s = Settings {
        frame_rate: FrameRate {
            pictures: 10,
            seconds: 1,
        },
        purpose: Use::Record,
        ..SMALL
    };
    let (mut encoder, mut packets) = new(&device, s);
    let written = Studio::new(&gpu, &s).encode_many(&mut encoder, &mut packets, 61);
    let keys: Vec<_> = written.iter().filter(|p| p.key).map(|p| p.number).collect();
    assert_eq!(keys, [1, 21, 41, 61]);
}

/// The scene is too easy to fill a rate, so the pictures here are noise.
#[test]
fn the_rate_follows_while_the_encoder_runs_and_no_key_picture_comes() {
    let (gpu, device) = encoding();
    for (profile, purpose) in [
        (Profile::H264High, Use::Live),
        (Profile::H264ConstrainedBaseline, Use::Live),
        (Profile::H264High, Use::Broadcast),
        (Profile::H264High, Use::Record),
    ] {
        let s = Settings {
            profile,
            width: 1280,
            height: 720,
            rate: 12_000_000,
            highest_rate: 16_000_000,
            purpose,
            ..SMALL
        };
        let (mut encoder, mut packets) = new(&device, s);
        let mut studio = Studio::new(&gpu, &s);
        studio.film = Film::noise(&gpu, s.input, s.width, s.height);
        let mut keys = 0;
        for rate in [12_000_000, 3_000_000, 16_000_000, 6_000_000] {
            encoder.set_rate(rate).expect("a rate below the highest");
            assert_eq!(encoder.settings().rate, rate);
            // the first second is the change, and a broadcast pays back first what it was ahead: at
            // most its bucket of a second, which is four at a quarter of the rate
            let change = if purpose == Use::Broadcast { 240 } else { 60 };
            let written = studio.encode_many(&mut encoder, &mut packets, change + 120);
            keys += written.iter().filter(|p| p.key).count();
            let bits = written[change as usize..]
                .iter()
                .map(|p| p.data.len() * 8)
                .sum::<usize>()
                / 2;
            println!("{profile:?} {purpose:?}: asked {rate}, wrote {bits} a second");
            let most = match purpose {
                Use::Live | Use::Broadcast => rate as usize * 6 / 5,
                // more than it aims for when the picture is hard, and this one is
                Use::Record => (rate as usize * 3).min(17_600_000),
            };
            let good = rate as usize * 4 / 5..most;
            assert!(good.contains(&bits), "{purpose:?} {rate}: {bits}");
        }
        let own = if purpose == Use::Record { 6 } else { 1 };
        assert_eq!(keys, own, "{purpose:?}");
        let above = encoder.set_rate(16_000_001);
        let want = SettingsError::AboveHighest {
            rate: 16_000_001,
            highest: 16_000_000,
        };
        assert!(matches!(above, Err(EncodeError::Settings(e)) if e == want));
        assert_eq!(encoder.settings().rate, 6_000_000);
        studio.encode(&mut encoder, false).expect("it goes on");
        take(&mut packets);
    }
}

/// Any stretch of the stream fits into the time it lasts and the bucket, however hard the pictures are and
/// whenever a key picture is asked for: so much a line or a server has to take at once.
#[test]
fn a_steady_stream_stays_within_its_bucket() {
    const PICTURES: u64 = 30;
    let (gpu, device) = encoding();
    let mut largest = Vec::new();
    for (purpose, bucket) in [(Use::Live, 0.2), (Use::Broadcast, 1.0)] {
        let s = Settings {
            width: 1280,
            height: 720,
            frame_rate: FrameRate {
                pictures: PICTURES as u32,
                seconds: 1,
            },
            rate: 8_000_000,
            highest_rate: 8_000_000,
            purpose,
            ..SMALL
        };
        let (mut encoder, mut packets) = new(&device, s);
        let mut studio = Studio::new(&gpu, &s);
        let mut other = Film::noise(&gpu, s.input, s.width, s.height);
        let mut sizes = Vec::new();
        for n in 0..PICTURES * 12 {
            // a cut from an easy film to a hard one, or back, at every second and a half
            if n > 0 && n % (PICTURES * 3 / 2) == 0 {
                std::mem::swap(&mut studio.film, &mut other);
            }
            let key = n % (PICTURES * 2) == 0;
            studio.encode(&mut encoder, key).expect("encode");
            let packet = take(&mut packets);
            assert_eq!(packet.key, key, "{n}");
            sizes.push(packet.data.len() as f64 * 8.0);
        }
        let rate = f64::from(s.rate);
        // how far the stream is ahead of its rate, in seconds
        let (mut ahead, mut most) = (0.0f64, 0.0f64);
        for bits in &sizes {
            ahead += bits / rate;
            most = most.max(ahead);
            ahead = (ahead - 1.0 / PICTURES as f64).max(0.0);
        }
        let one = sizes.iter().copied().fold(0.0, f64::max) / rate;
        println!("{purpose:?}: {most:.3} s ahead at most, the largest picture is {one:.3} s");
        assert!(most <= bucket, "{purpose:?}: {most:.3} s");
        largest.push(one);
    }
    // what it is for: a picture that needs it gets more at once
    assert!(largest[1] > largest[0] * 1.5, "{largest:?}");
}

/// An encoder made with a low rate writes it from the start, though it is made for the highest.
#[test]
fn the_first_rate_is_the_one_of_the_settings() {
    let (gpu, device) = encoding();
    let s = Settings {
        width: 1280,
        height: 720,
        rate: 3_000_000,
        highest_rate: 60_000_000,
        ..SMALL
    };
    let (mut encoder, mut packets) = new(&device, s);
    let mut studio = Studio::new(&gpu, &s);
    studio.film = Film::noise(&gpu, s.input, s.width, s.height);
    let written = studio.encode_many(&mut encoder, &mut packets, 180);
    let bits = written.iter().map(|p| p.data.len() * 8).sum::<usize>() / 3;
    println!("{bits} bits a second");
    assert!((2_000_000..4_000_000).contains(&bits), "{bits}");
}

#[test]
fn other_planes_are_refused_and_the_encoder_goes_on() {
    let (gpu, device) = encoding();
    let (mut encoder, mut packets) = new(&device, SMALL);
    let mut studio = Studio::new(&gpu, &SMALL);
    let wide = Canvas::new(&gpu, PixelFormat::Yuv422, SMALL.width, SMALL.height);
    let one = &wide.planes[..1];
    for planes in [&wide.planes[..], one, &[]] {
        let picture = OwnPicture {
            planes,
            after: None,
        };
        // SAFETY: refused before anything is done with them.
        let refused = unsafe { encoder.encode(picture, 0, false) };
        assert!(matches!(refused, Err(EncodeError::BadPlanes(_))));
    }
    assert_eq!(studio.encode(&mut encoder, false).expect("encode"), 1);
    assert!(take(&mut packets).key);
}

#[test]
fn packets_nobody_takes_stop_the_encoder_and_not_the_program() {
    let (gpu, device) = encoding();
    let (mut encoder, mut packets) = new(&device, SMALL);
    let mut studio = Studio::new(&gpu, &SMALL);
    for _ in 0..MAX_WAITING {
        studio.encode(&mut encoder, false).expect("encode");
    }
    let canvas = &mut studio.canvases[0];
    canvas.draw(&studio.film, 0);
    canvas.wait();
    let picture = OwnPicture {
        planes: &canvas.planes,
        after: None,
    };
    // SAFETY: as in `Studio::encode`; drawn already.
    let full = unsafe { encoder.encode(picture, 0, true) };
    assert!(matches!(full, Err(EncodeError::PacketsWait)), "{full:?}");
    let first = drain(&mut packets, MAX_WAITING as u64);
    // SAFETY: as above.
    let done = unsafe { encoder.encode(picture, 0, false) }.expect("there is room again");
    assert_eq!(done.number, MAX_WAITING as u64 + 1);
    let last = take(&mut packets);
    assert_eq!((last.number, last.key), (done.number, false));
    let stream = [bytes(&first), last.data].concat();
    let which: Vec<_> = (0..MAX_WAITING as u64).chain([0]).collect();
    compare(&SMALL, &stream, &which);
}

#[test]
fn the_last_packets_come_after_the_encoders_end() {
    let (gpu, device) = encoding();
    let (mut encoder, mut packets) = new(&device, SMALL);
    let mut studio = Studio::new(&gpu, &SMALL);
    for _ in 0..5 {
        studio.encode(&mut encoder, false).expect("encode");
    }
    drop(encoder);
    let written = drain(&mut packets, 5);
    compare(&SMALL, &bytes(&written), &[0, 1, 2, 3, 4]);
    let end = packets.next_packet(LIMIT);
    assert!(matches!(end, Err(EncodeError::Ended)), "{end:?}");
}

/// A stream for the web and a recording of the same program, each on a thread of its own: the card
/// has one encode queue for both.
#[test]
fn two_encoders_of_one_device_write_at_the_same_time() {
    const COUNT: u64 = 240;
    let (gpu, device) = encoding();
    let settings = [
        SMALL,
        Settings {
            profile: Profile::H265Main,
            input: PixelFormat::Rgba,
            purpose: Use::Record,
            ..SMALL
        },
    ];
    // drawn before, so only the encoders use the card at the same time
    let drawn = settings.map(|s| {
        let film = Film::new(&gpu, s.input, s.width, s.height);
        let canvas = |n| {
            let mut canvas = Canvas::new(&gpu, s.input, s.width, s.height);
            canvas.draw(&film, n);
            canvas.wait();
            canvas
        };
        (0..scene::LENGTH).map(canvas).collect::<Vec<_>>()
    });
    std::thread::scope(|threads| {
        for (s, drawn) in settings.iter().zip(&drawn) {
            let (mut encoder, mut packets) = new(&device, *s);
            let planes: Vec<_> = drawn.iter().map(|c| c.planes.clone()).collect();
            threads.spawn(move || {
                let mut stream = Vec::new();
                for n in 0..COUNT {
                    let picture = OwnPicture {
                        planes: &planes[(n % scene::LENGTH) as usize],
                        after: None,
                    };
                    // SAFETY: images of this device in GENERAL, of the copy queue's family, drawn
                    // before and never again.
                    unsafe { encoder.encode(picture, 0, false) }.expect("encode");
                    stream.extend(take(&mut packets).data);
                }
                let which: Vec<_> = (0..COUNT).collect();
                let worst = compare(s, &stream, &which);
                assert!(worst.iter().all(|w| *w > 40.0), "{s:?}: {worst:?}");
            });
        }
    });
}

#[test]
fn encoders_come_and_go_and_leave_nothing() {
    const MIB: u64 = 1 << 20;
    let (gpu, device) = encoding();
    let mut settled = 0;
    let mut held = 0;
    for round in 0..40 {
        let s = Settings {
            input: [PixelFormat::Yuv422, PixelFormat::Rgba][round % 2],
            ..SMALL
        };
        let (mut encoder, mut packets) = new(&device, s);
        let mut studio = Studio::new(&gpu, &s);
        studio.encode_many(&mut encoder, &mut packets, 3);
        held = gpu.memory_used();
        drop((encoder, packets, studio));
        if round == 9 {
            settled = gpu.memory_used();
        }
    }
    let after = gpu.memory_used();
    println!("{} MiB held, {} MiB after", held / MIB, after / MIB);
    let one = held - after.min(held);
    assert!(one > 2 * MIB, "the count sees an encoder: {one}");
    assert!(after < settled + one, "{after} {settled}");
}

/// A service keeps its device and makes encoders for months (vstack#153).
#[test]
fn encoders_that_are_gone_leave_no_open_file() {
    let (gpu, device) = encoding();
    for input in [PixelFormat::Yuv422, PixelFormat::Rgba] {
        let s = Settings { input, ..SMALL };
        let mut studio = Studio::new(&gpu, &s);
        let mut open = Vec::new();
        for _ in 0..8 {
            let (mut encoder, mut packets) = new(&device, s);
            studio.read.fill(0); // of this encoder's timeline
            studio.encode_many(&mut encoder, &mut packets, 3);
            drop((encoder, packets));
            open.push(open_files());
        }
        println!("{input:?}: {open:?}");
        assert_eq!(open[1], open[7], "{input:?}: {open:?}");
    }
}

/// One goes while the other has pictures on the way: nothing the other still needs goes with it.
#[test]
fn an_encoder_writes_on_while_others_come_and_go() {
    let (gpu, device) = encoding();
    let s = Settings {
        input: PixelFormat::Rgba,
        ..SMALL
    };
    // drawn before: the canvases of two threads cannot share a queue
    let film = Film::new(&gpu, s.input, s.width, s.height);
    let canvas = |n| {
        let mut canvas = Canvas::new(&gpu, s.input, s.width, s.height);
        canvas.draw(&film, n);
        canvas.wait();
        canvas
    };
    let drawn: Vec<_> = (0..scene::LENGTH).map(canvas).collect();
    let planes: Vec<_> = drawn.iter().map(|c| c.planes.clone()).collect();
    let write = |encoder: &mut CardEncoder, packets: &mut Packets, n: u64| {
        let picture = OwnPicture {
            planes: &planes[(n % scene::LENGTH) as usize],
            after: None,
        };
        // SAFETY: images of this device in GENERAL, of the copy queue's family, drawn before and
        // never again.
        unsafe { encoder.encode(picture, 0, false) }.expect("encode");
        if n == 0 {
            return Vec::new();
        }
        take(packets).data
    };
    let gone = AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            for _ in 0..8 {
                let (mut encoder, mut packets) = new(&device, s);
                for n in 0..3 {
                    write(&mut encoder, &mut packets, n);
                }
                // with its last picture on the way
            }
            gone.store(true, Relaxed);
        });
        let (mut encoder, mut packets) = new(&device, s);
        let (mut stream, mut count) = (Vec::new(), 0);
        while !gone.load(Relaxed) {
            stream.extend(write(&mut encoder, &mut packets, count));
            count += 1;
        }
        stream.extend(take(&mut packets).data);
        println!("{count} pictures beside 8 encoders");
        let which: Vec<_> = (0..count).collect();
        let worst = compare(&s, &stream, &which);
        assert!(worst.iter().all(|w| *w > 40.0), "{worst:?}");
    });
}

fn open_files() -> usize {
    std::fs::read_dir("/proc/self/fd").expect("/proc").count()
}

#[test]
fn a_device_that_cannot_encode_is_refused_and_not_used() {
    let gpu = Gpu::drawing();
    // SAFETY: live handles; the missing extensions are what is tested.
    let device = unsafe { EncodeDevice::new(&gpu.instance, gpu.physical, &gpu.device, 0) };
    match device {
        Err(EncodeError::NotEnabled(what)) => assert_eq!(what, "VK_KHR_timeline_semaphore"),
        other => panic!("{other:?}"),
    }
    // SAFETY: null is refused before it is used.
    let null = unsafe { EncodeDevice::from_raw(0, 0, 0, 0) };
    assert!(null.is_err());
}

#[test]
fn a_picture_larger_than_the_card_encodes_is_refused() {
    let (_, device) = encoding();
    let s = Settings {
        width: 16384,
        height: 16384,
        ..SMALL
    };
    let refused = CardEncoder::new(&device, s);
    println!("{:?}", refused.as_ref().err().map(ToString::to_string));
    assert!(matches!(refused, Err(EncodeError::Unsupported(_))));
    let bad = Settings { rate: 0, ..SMALL };
    let refused = CardEncoder::new(&device, bad).map(|_| ());
    let none = matches!(refused, Err(EncodeError::Settings(SettingsError::NoRate)));
    assert!(none);
}

/// The entry for a program that has no `ash` objects.
#[test]
fn raw_handles_serve_as_well() {
    let (gpu, queue) = encoding_gpu();
    let handles = (
        gpu.instance.handle().as_raw(),
        gpu.physical.as_raw(),
        gpu.device.handle().as_raw(),
    );
    // SAFETY: made with what `Requirements` says, never destroyed, and that queue is the encoder's.
    let device = unsafe { EncodeDevice::from_raw(handles.0, handles.1, handles.2, queue) };
    let device = device.expect("the program's device");
    let (mut encoder, mut packets) = new(&device, SMALL);
    let mut studio = Studio::new(&gpu, &SMALL);
    let written = studio.encode_many(&mut encoder, &mut packets, 3);
    compare(&SMALL, &bytes(&written), &[0, 1, 2]);
}

fn is_send<T: Send>(_: &T) {}

#[test]
fn an_encoder_and_its_packets_can_go_to_threads_of_their_own() {
    let (gpu, device) = encoding();
    let (mut encoder, mut packets) = new(&device, SMALL);
    is_send(&encoder);
    let taker = std::thread::spawn(move || drain(&mut packets, 100));
    let mut studio = Studio::new(&gpu, &SMALL);
    for _ in 0..100 {
        studio.encode(&mut encoder, false).expect("encode");
    }
    let written = taker.join().expect("the other thread");
    let which: Vec<_> = (0..100).collect();
    compare(&SMALL, &bytes(&written), &which);
}
