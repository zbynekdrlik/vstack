//! `card_share_latency [SECONDS] [card|cpu]`: how long a picture takes from one program to the
//! other. A writer in a process of its own draws 1920x1080 4:2:2 pictures, 60 a second, and stamps
//! each right before its commit. This process takes each one, copies it on the card (or to the
//! CPU's memory), waits for its fence and checks that the picture still stood.
//!
//! The time includes the rest of the writer's work on the card, the wake-up and the copy. It needs
//! an NVIDIA card, see `.claude/rules/card-share.md`.

#[cfg(target_os = "linux")]
#[path = "../tests/card/gpu.rs"]
mod gpu;
#[cfg(target_os = "linux")]
#[path = "../tests/card/pictures.rs"]
mod pictures;

#[cfg(target_os = "linux")]
fn main() {
    use card_share::vulkan::CardPictures;
    use card_share::{ShareName, ShareReader};
    use gpu::{now_ns, Entry, Gpu};
    use pictures::Copier;
    use std::time::Duration;

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [role, base] = &args[..] {
        if role == "--writer" {
            return writer(&ShareName::under(base, "latency").expect("a name"));
        }
    }
    let seconds: u64 = args
        .first()
        .map_or(10, |s| s.parse().expect("a number of seconds"));
    let to_cpu = args.get(1).is_some_and(|to| to == "cpu");

    let base = tempfile::tempdir().expect("a directory");
    let mut child = std::process::Command::new(std::env::current_exe().expect("this program"))
        .arg("--writer")
        .arg(base.path())
        .spawn()
        .expect("start the writer");
    let name = ShareName::under(base.path(), "latency").expect("a name");
    let gpu = Gpu::computing();
    let card = gpu.card(Entry::Ash);
    let mut share = loop {
        match ShareReader::connect(&name) {
            Ok(share) => break share,
            Err(e) => {
                let ended = child.try_wait().expect("look at the writer");
                assert!(ended.is_none(), "the writer ended: {e}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    let pictures = CardPictures::open(&card, &mut share).expect("open");
    let mut copier = if to_cpu {
        Copier::new(&gpu, share.spec())
    } else {
        Copier::on_card(&gpu, share.spec())
    };

    let (mut times, mut missed, mut refused, mut last) = (Vec::new(), 0, 0, 0);
    // the first second warms up both programs
    let from = now_ns() + 1_000_000_000;
    let end = from + seconds as i64 * 1_000_000_000;
    while now_ns() < end {
        share.wait(Duration::from_millis(100)).expect("the writer");
        let p = pictures.newest_finished(&share, Duration::from_millis(15));
        let Some(p) = p.expect("look").filter(|p| p.number > last) else {
            continue;
        };
        copier.start(&pictures, &p, 0);
        copier.wait();
        let took = now_ns() - p.grid_ns;
        let stood = share.still_valid(&p);
        if p.grid_ns >= from {
            missed += p.number - last - 1;
            refused += u32::from(!stood);
            times.push(took);
        }
        last = p.number;
    }
    child.kill().expect("end the writer");
    child.wait().expect("the writer's end");

    times.sort();
    let at = |per_mille: usize| times[(times.len() - 1) * per_mille / 1000] as f64 / 1e6;
    println!(
        "{} pictures, copied {}: p50 {:.2} p99 {:.2} max {:.2} ms; missed {missed}, refused {refused}",
        times.len(),
        if to_cpu { "to the CPU" } else { "on the card" },
        at(500),
        at(990),
        at(1000)
    );
    let load = std::fs::read_to_string("/proc/loadavg").expect("the load");
    println!("load of the machine: {}", load.trim());
}

#[cfg(target_os = "linux")]
fn writer(name: &card_share::ShareName) {
    use card_share::{PixelFormat, ShareSpec};
    use gpu::{now_ns, Entry, Gpu};
    use pictures::{How, Painter};
    use std::time::{Duration, Instant};

    let spec = ShareSpec {
        width: 1920,
        height: 1080,
        format: PixelFormat::Yuv422,
        slots: 3,
    };
    let gpu = Gpu::drawing();
    let card = gpu.card(Entry::Ash);
    let mut w = card_share::vulkan::CardWriter::bind(&card, name, &spec, None).expect("bind");
    let mut painter = Painter::new(&gpu, spec.slots);
    let from = Instant::now();
    for n in 1..=u64::MAX {
        let due = from + Duration::from_nanos(16_666_667 * n);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        painter.draw(&mut w, n, How::Plain, now_ns);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
