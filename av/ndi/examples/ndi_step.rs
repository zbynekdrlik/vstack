//! vstack#130: how far apart does a sender stamp one picture on its several sources?
//! Receives them side by side and gives, for each picture of the first, the distance to the
//! nearest of every other, by the timecode or by the moment it was handed to NDI.
//!
//! `cargo run --release -p av-ndi --example ndi_step -- timecode|handed <secs> "<NDI name>" "<NDI name>"...`

use av_ndi::ndi::NdiReceiver;
use std::time::{Duration, Instant};

fn stamps(name: &str, handed: bool, secs: u64) -> anyhow::Result<Vec<i64>> {
    let mut rx = NdiReceiver::connect(name, 10)?;
    let mut out = Vec::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        if let Some(f) = rx.capture_held_video(100)? {
            out.push(if handed {
                f.handed_over_100ns()
            } else {
                f.timecode_100ns()
            });
        }
    }
    Ok(out)
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: ndi_step timecode|handed <secs> <name>...";
    let handed = match args.next().as_deref() {
        Some("handed") => true,
        Some("timecode") => false,
        _ => anyhow::bail!(usage),
    };
    let secs: u64 = args.next().expect(usage).parse()?;
    let names: Vec<String> = args.collect();
    let runs: Vec<_> = names
        .iter()
        .cloned()
        .map(|n| std::thread::spawn(move || stamps(&n, handed, secs)))
        .collect();
    let mut all = Vec::new();
    for r in runs {
        all.push(r.join().expect("a receiver thread panicked")?);
    }
    let (first, others) = all.split_first().expect("name at least one source");
    println!("{}: {} pictures", names[0], first.len());
    for (name, codes) in names[1..].iter().zip(others) {
        let (Some(from), Some(to)) = (codes.first(), codes.last()) else {
            anyhow::bail!("{name}: no picture");
        };
        let mut off: Vec<i64> = first
            .iter()
            .filter(|t| (from..=to).contains(t))
            .map(|t| codes.iter().map(|c| (c - t).abs()).min().unwrap_or(0) / 10)
            .collect();
        off.sort_unstable();
        anyhow::ensure!(!off.is_empty(), "{name}: no common time");
        let same = off.iter().filter(|&&d| d == 0).count();
        let at = |p: usize| off[(off.len() - 1) * p / 100];
        println!(
            "{name}: {} pictures, {same} of {} the same stamp, distance us p50 {} p99 {} max {}",
            codes.len(),
            off.len(),
            at(50),
            at(99),
            at(100)
        );
    }
    Ok(())
}
