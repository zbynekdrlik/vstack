//! vstack#51 fps backoff: does taking FEWER pictures from an NDI receiver lower the process's
//! CPU, or does the SDK decode every frame on its own threads whether it is captured or not?
//!
//! One receiver per step on the named source; each step captures for `secs` and reports the
//! process CPU (getrusage, 100 = one core), the pictures taken per second and their size:
//!
//! - `every`: every picture captured and given back at once (what vdisplay does now);
//! - `1/N`: a picture captured, then the receiver left alone for N-1 frame periods
//!   (the SDK queues or drops what arrives meanwhile);
//! - `lowest`: every picture of the source's low-bandwidth proxy stream.
//!
//! `cargo run --release -p vdisplay --example ndi_rate_cost -- "<NDI name>" [secs] [own | uyvy | bgrx] [nstack]`
//! (`own`: the library's own form, what vdisplay asks for on a YUV screen, vstack#170; `nstack`: with our
//! own library, vstack#154). Never on a source that is on the air: a receiver that joins can stop its
//! sender for a second for everybody (zbynekdrlik/nstack#31).

use av_ndi::ndi::{Held, NdiLibrary, NdiReceiver, RecvBandwidth, RecvColor, RecvOptions};
use std::time::{Duration, Instant};

/// The calling thread's own CPU (µs): what `capture_held` itself costs, the rest of the
/// process's is the SDK's own threads.
fn thread_cpu_us() -> i64 {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut u) };
    let t = |v: libc::timeval| v.tv_sec * 1_000_000 + v.tv_usec;
    t(u.ru_utime) + t(u.ru_stime)
}

fn cpu_us() -> i64 {
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let t = |v: libc::timeval| v.tv_sec * 1_000_000 + v.tv_usec;
    t(u.ru_utime) + t(u.ru_stime)
}

/// Capture for `secs`, sleeping `gap` after each picture. Returns (process cpu %, pictures/s,
/// w x h, the capturing thread's own cpu %).
fn step(rx: &mut NdiReceiver, secs: u64, gap: Duration) -> (f64, f64, String, f64) {
    // settle: let the receiver reach its steady state first
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_secs(3) {
        let _ = rx.capture_held(40);
    }
    let (c0, t0, own0) = (cpu_us(), Instant::now(), thread_cpu_us());
    let mut pictures = 0u64;
    let mut size = String::new();
    while t0.elapsed() < Duration::from_secs(secs) {
        if let Ok(Some(Held::Video(v))) = rx.capture_held(40) {
            pictures += 1;
            size = format!("{}x{}", v.width(), v.height());
            drop(v);
            if !gap.is_zero() {
                std::thread::sleep(gap);
            }
        }
    }
    if let Some(what) = rx.refused() {
        size = format!("no pictures: the source gives {what} in the library's own form");
    }
    let wall = t0.elapsed().as_secs_f64();
    let cpu = (cpu_us() - c0) as f64 / 1e4 / wall;
    let own = (thread_cpu_us() - own0) as f64 / 1e4 / wall;
    (cpu, pictures as f64 / wall, size, own)
}

fn connect(name: &str, options: RecvOptions) -> anyhow::Result<NdiReceiver> {
    let want = name.to_string();
    NdiReceiver::connect_with_options(10, name, options, move |list, _| {
        list.iter().find(|s| s.name == want).map(|s| s.name.clone())
    })
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let name = args
        .next()
        .expect("usage: ndi_rate_cost <NDI name> [secs] [own | uyvy | bgrx] [nstack]");
    let secs: u64 = args.next().map(|a| a.parse()).transpose()?.unwrap_or(20);
    let color = match args.next().as_deref() {
        Some("uyvy") => RecvColor::UyvyBgra,
        Some("own") => RecvColor::UyvyUyva,
        _ => RecvColor::BgrxBgra,
    };
    let library = match args.next().as_deref() {
        Some("nstack") => NdiLibrary::Nstack,
        _ => NdiLibrary::Sdk,
    };
    let full = RecvOptions {
        color,
        bandwidth: RecvBandwidth::Highest,
        library,
    };
    // the source's period, from a first step that takes every picture
    let mut rx = connect(&name, full)?;
    let (cpu, fps, size, own) = step(&mut rx, secs, Duration::ZERO);
    println!("every   {size} {fps:6.2} pictures/s  cpu {cpu:5.1} % (capture thread {own:4.1} %)");
    let period = Duration::from_secs_f64(1.0 / fps.max(1.0));
    for n in [2u32, 4, 8] {
        // a fresh receiver, so no queue state carries over from the step before
        drop(rx);
        rx = connect(&name, full)?;
        let (cpu, got, size, own) = step(&mut rx, secs, period * (n - 1));
        println!(
            "1/{n}     {size} {got:6.2} pictures/s  cpu {cpu:5.1} % (capture thread {own:4.1} %)"
        );
    }
    drop(rx);
    let mut rx = connect(
        &name,
        RecvOptions {
            color,
            bandwidth: RecvBandwidth::Lowest,
            library,
        },
    )?;
    let (cpu, got, size, own) = step(&mut rx, secs, Duration::ZERO);
    println!("lowest  {size} {got:6.2} pictures/s  cpu {cpu:5.1} % (capture thread {own:4.1} %)");
    drop(rx);
    // the idle floor: the library loaded, no receiver
    let (c0, t0) = (cpu_us(), Instant::now());
    std::thread::sleep(Duration::from_secs(secs.min(10)));
    let idle = (cpu_us() - c0) as f64 / 1e4 / t0.elapsed().as_secs_f64();
    println!("none    -           -          cpu {idle:5.1} %");
    Ok(())
}
