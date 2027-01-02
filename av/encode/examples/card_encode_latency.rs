//! `card_encode_latency [SECONDS] [baseline|h264|h265] [live|broadcast|record] [large]`: how long a picture
//! takes from the program that drew it to its packet. A writer in a process of its own draws 1920x1080
//! 4:2:2 pictures, 60 a second, and stamps each right before its commit. This process encodes each one,
//! 4:2:0 at 12 Mbit/s, and another thread takes the packets. `large` is 3840x2160, 30 a second, 42 Mbit/s.
//!
//! The time includes the rest of the writer's work on the card, the wake-up, the copy and the
//! encoding. It needs an NVIDIA card, see `.claude/rules/card-encode.md`, and the writer built:
//! `cargo build --release -p card-encode --features vulkan --bins`.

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
#[path = "../tests/card/writer.rs"]
mod writer;

#[cfg(target_os = "linux")]
fn main() {
    use card_encode::vulkan::{CardEncoder, EncodeError};
    use card_encode::{FrameRate, PixelFormat, Profile, Settings, Use};
    use card_share::vulkan::CardPictures;
    use card_share::ShareReader;
    use std::time::Duration;

    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: u64 = args
        .first()
        .map_or(30, |s| s.parse().expect("a number of seconds"));
    let profile = match args.get(1).map(String::as_str) {
        None | Some("h264") => Profile::H264High,
        Some("baseline") => Profile::H264ConstrainedBaseline,
        Some("h265") => Profile::H265Main,
        Some(other) => panic!("{other}: baseline, h264 or h265"),
    };
    let purpose = match args.get(2).map(String::as_str) {
        None | Some("live") => Use::Live,
        Some("broadcast") => Use::Broadcast,
        Some("record") => Use::Record,
        Some(other) => panic!("{other}: live, broadcast or record"),
    };
    let (width, height, pictures, rate) = match args.get(3).map(String::as_str) {
        None => (1920, 1080, 60, 12_000_000),
        Some("large") => (3840, 2160, 30, 42_000_000),
        Some(other) => panic!("{other}: large or nothing"),
    };
    let settings = Settings {
        profile,
        input: PixelFormat::Yuv422,
        width,
        height,
        frame_rate: FrameRate {
            pictures,
            seconds: 1,
        },
        rate,
        highest_rate: rate,
        purpose,
    };
    let here = std::env::current_exe().expect("this program");
    let target = here.ancestors().nth(2).expect("the target directory");
    let program = target.join("card-encode-test-program");
    let writer = writer::Writer::new(&program, &settings, 3, "clock");

    let (gpu, device) = film::encoding();
    let mut share = ShareReader::connect(&writer.name).expect("connect");
    let pictures = CardPictures::open(&gpu.card(gpu::Entry::Ash), &mut share).expect("open");
    let (mut encoder, mut packets) = CardEncoder::new(&device, settings).expect("an encoder");
    // the first second warms up both programs
    let from = gpu::now_ns() + 1_000_000_000;
    let end = from + seconds as i64 * 1_000_000_000;
    let taker = std::thread::spawn(move || {
        let (mut times, mut bytes) = (Vec::new(), 0);
        loop {
            match packets.next_packet(Duration::from_secs(20)) {
                Ok(Some(p)) if p.grid_ns >= from => {
                    times.push(gpu::now_ns() - p.grid_ns);
                    bytes += p.data.len();
                }
                Ok(Some(_)) => {}
                Err(EncodeError::Ended) => return (times, bytes),
                other => panic!("{other:?}"),
            }
        }
    });
    // the writer draws 60 a second
    let every = u64::from(60 / settings.frame_rate.pictures);
    let (mut last, mut missed, mut refused, mut calls) = (0, 0, 0, Vec::new());
    while gpu::now_ns() < end {
        share.wait(Duration::from_millis(100)).expect("the writer");
        let p = pictures.newest_finished(&share, Duration::from_millis(15));
        let Some(p) = p.expect("look").filter(|p| p.number / every > last) else {
            continue;
        };
        let start = gpu::now_ns();
        // SAFETY: opened on this device; nobody else acquires the picture.
        let done = unsafe { encoder.encode_shared(&pictures, &share, &p, false) };
        if p.grid_ns >= from {
            calls.push(gpu::now_ns() - start);
            missed += p.number / every - last - 1;
            refused += u32::from(done.expect("encode").is_none());
        }
        last = p.number / every;
    }
    drop(encoder);
    let (times, bytes) = taker.join().expect("the packets");

    println!(
        "{profile:?} {purpose:?} {width}x{height}, {} pictures, missed {missed}, refused {refused}",
        times.len()
    );
    show("from the writer's commit to the packet", times);
    show("the encoder's call", calls);
    let rate = bytes as f64 * 8.0 / 1e6 / seconds as f64;
    let load = std::fs::read_to_string("/proc/loadavg").expect("the load");
    println!("{rate:.1} Mbit/s; load of the machine: {}", load.trim());
}

#[cfg(target_os = "linux")]
fn show(what: &str, mut times: Vec<i64>) {
    times.sort_unstable();
    let at = |per_mille: usize| times[(times.len() - 1) * per_mille / 1000] as f64 / 1e6;
    let (p50, p99, max) = (at(500), at(990), at(1000));
    println!("{what}: p50 {p50:.2} p99 {p99:.2} max {max:.2} ms");
}

#[cfg(not(target_os = "linux"))]
fn main() {}
