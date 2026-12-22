//! The other program of the card's tests, and of the latency example.
//!
//! `writer NAME BASE FORMAT WIDTH HEIGHT SLOTS TIME`: draw the scene 60 times a second until the
//! standard input closes or this is killed. A picture's time is its number times 1000 (`number`) or
//! the clock right before its commit (`clock`). It prints `up` when its pictures can be read.

#[cfg(target_os = "linux")]
mod film;
#[cfg(target_os = "linux")]
#[path = "../../../share/tests/card/gpu.rs"]
mod gpu;
#[cfg(target_os = "linux")]
mod scene;

#[cfg(target_os = "linux")]
fn main() {
    use card_share::vulkan::ash::vk;
    use card_share::vulkan::CardWriter;
    use card_share::{ShareName, ShareSpec};
    use gpu::{format_named, now_ns, Entry, Gpu, LIMIT};
    use std::io::Read;
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let ["writer", name, base, format, width, height, slots, time] = args[..] else {
        panic!("arguments: {args:?}");
    };
    std::thread::spawn(|| {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        std::process::exit(0);
    });
    let spec = ShareSpec {
        width: width.parse().expect("a width"),
        height: height.parse().expect("a height"),
        format: format_named(format),
        slots: slots.parse().expect("a number"),
    };
    let gpu = Gpu::drawing();
    let film = film::Film::new(&gpu, spec.format, spec.width, spec.height);
    let card = gpu.card(Entry::Ash);
    let name = ShareName::under(base, name).expect("a name");
    let mut w = CardWriter::bind(&card, &name, &spec, None).expect("bind");
    let mut turns: Vec<_> = (0..spec.slots).map(|_| (gpu.commands(), 0)).collect();
    let from = Instant::now();
    for n in 1u64.. {
        let due = from + Duration::from_nanos(16_666_667 * n);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let drawing = w.begin();
        let (commands, last) = &mut turns[drawing.slot()];
        assert!(w.wait_finished(*last, LIMIT).expect("wait"), "the card");
        *last = drawing.signal();
        gpu.begin(*commands);
        // SAFETY: recorded for this device's queue family.
        unsafe { w.record_begin(*commands, &drawing) };
        film.record(&gpu, *commands, drawing.planes(), n);
        // SAFETY: as above.
        unsafe { w.record_end(*commands, &drawing, gpu.family) };
        let signal = Some((w.timeline(), drawing.signal()));
        gpu.submit(*commands, None, signal, vk::Fence::null());
        let time = if time == "clock" {
            now_ns()
        } else {
            n as i64 * 1000
        };
        assert_eq!(w.commit(drawing, time).expect("commit"), n);
        if n == 1 {
            println!("up");
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
