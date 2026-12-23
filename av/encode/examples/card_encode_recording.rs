//! `card_encode_recording [SECONDS]`: whether the card has the time for a camera's recording with all
//! of its colour (a 4:2:2 picture into H.265 4:4:4, 100 Mbit/s) beside the program's (4:2:0, 20
//! Mbit/s), both 1920x1080 with 30 pictures a second. First each alone, then both, each picture of
//! one at the same moment as one of the other. The pictures are noisy, so they fill the rate.
//!
//! The time is from the moment a picture is due to its packet, so a picture that waits for the one
//! before it counts as late. It needs a card that encodes, see
//! `.claude/rules/card-encode.md`.

#[cfg(target_os = "linux")]
#[path = "../tests/card/film.rs"]
mod film;
#[cfg(target_os = "linux")]
#[path = "../../share/tests/card/gpu.rs"]
mod gpu;
#[cfg(target_os = "linux")]
#[path = "../tests/card/scene.rs"]
mod scene;

#[cfg(target_os = "linux")]
fn main() {
    use card_encode::{FrameRate, PixelFormat, Profile, Settings, Use};
    use card_share::vulkan::Plane;

    let seconds: u64 = std::env::args()
        .nth(1)
        .map_or(20, |s| s.parse().expect("a number of seconds"));
    let of = |profile, input, rate| Settings {
        profile,
        input,
        width: 1920,
        height: 1080,
        frame_rate: FrameRate {
            pictures: 30,
            seconds: 1,
        },
        rate,
        highest_rate: rate,
        purpose: Use::Record,
    };
    let camera = of(Profile::H265Main444, PixelFormat::Yuv422, 100_000_000);
    let program = of(Profile::H265Main, PixelFormat::Yuv420, 20_000_000);
    let (gpu, device) = film::encoding();
    let drawn = [camera, program].map(|s| {
        let film = film::Film::noise(&gpu, s.input, s.width, s.height);
        let canvas = |n| {
            let mut canvas = film::Canvas::new(&gpu, s.input, s.width, s.height);
            canvas.draw(&film, n);
            canvas.wait();
            canvas
        };
        (0..scene::LENGTH).map(canvas).collect::<Vec<_>>()
    });
    let planes = drawn.each_ref().map(|canvases| {
        let planes = canvases.iter().map(|c| c.planes.clone());
        planes.collect::<Vec<Vec<Plane>>>()
    });
    run(
        "the camera alone",
        &device,
        &[(camera, &planes[0])],
        seconds,
    );
    run(
        "the program alone",
        &device,
        &[(program, &planes[1])],
        seconds,
    );
    let both = [(camera, &planes[0][..]), (program, &planes[1])];
    run("both at once", &device, &both, seconds);
    let load = std::fs::read_to_string("/proc/loadavg").expect("the load");
    println!("load of the machine: {}", load.trim());
}

/// Encode each stream on a thread of its own.
#[cfg(target_os = "linux")]
fn run(
    what: &str,
    device: &card_encode::vulkan::EncodeDevice,
    streams: &[(card_encode::Settings, &[Vec<card_share::vulkan::Plane>])],
    seconds: u64,
) {
    use card_encode::vulkan::{CardEncoder, OwnPicture};
    use std::sync::{Barrier, OnceLock};
    use std::time::{Duration, Instant};

    println!("{what}:");
    // the clock starts when every encoder is made: that takes a while
    let (made, clock) = (Barrier::new(streams.len()), OnceLock::new());
    let (made, clock) = (&made, &clock);
    std::thread::scope(|threads| {
        for &(settings, planes) in streams {
            threads.spawn(move || {
                let (mut encoder, mut packets) =
                    CardEncoder::new(device, settings).expect("an encoder");
                made.wait();
                let start = *clock.get_or_init(|| Instant::now() + Duration::from_millis(200));
                let due = move |n: u64| start + Duration::from_nanos(n * 1_000_000_000 / 30);
                let count = seconds * 30;
                let taker = std::thread::spawn(move || {
                    let (mut times, mut bytes) = (Vec::new(), 0);
                    for n in 0..count {
                        let packet = packets.next_packet(Duration::from_secs(20));
                        let packet = packet.expect("a packet").expect("in time");
                        times.push(due(n).elapsed());
                        bytes += packet.data.len() as u64;
                    }
                    (times, bytes)
                });
                for n in 0..count {
                    std::thread::sleep(due(n).saturating_duration_since(Instant::now()));
                    let picture = OwnPicture {
                        planes: &planes[(n % scene::LENGTH) as usize],
                        after: None,
                    };
                    // SAFETY: images of this device in GENERAL, of the copy queue's family, drawn
                    // before and never again.
                    unsafe { encoder.encode(picture, 0, false) }.expect("encode");
                }
                let (mut times, bytes) = taker.join().expect("the packets");
                times.sort_unstable();
                let at = |per_mille: usize| {
                    times[(times.len() - 1) * per_mille / 1000].as_secs_f64() * 1e3
                };
                println!(
                    "  {:?} from {:?}: p50 {:.2} p99 {:.2} max {:.2} ms, {:.1} Mbit/s",
                    settings.profile,
                    settings.input,
                    at(500),
                    at(990),
                    at(1000),
                    bytes as f64 * 8.0 / 1e6 / seconds as f64
                );
            });
        }
    });
}

#[cfg(not(target_os = "linux"))]
fn main() {}
