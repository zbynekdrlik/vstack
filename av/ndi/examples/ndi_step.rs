//! vstack#130: do several sources of one sender stamp the same picture with the same timecode?
//! Receives them side by side and gives, for each picture of the first, the distance to the
//! nearest timecode of every other.
//!
//! `cargo run --release -p av-ndi --example ndi_step -- <secs> "<NDI name>" "<NDI name>"...`

use av_ndi::ndi::NdiReceiver;
use std::time::{Duration, Instant};

fn timecodes(name: &str, secs: u64) -> anyhow::Result<Vec<i64>> {
    let mut rx = NdiReceiver::connect(name, 10)?;
    let mut out = Vec::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        if let Some(f) = rx.capture_frame(100)? {
            out.push(f.timecode_100ns);
        }
    }
    Ok(out)
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let secs: u64 = args
        .next()
        .expect("usage: ndi_step <secs> <name>...")
        .parse()?;
    let names: Vec<String> = args.collect();
    let runs: Vec<_> = names
        .iter()
        .cloned()
        .map(|n| std::thread::spawn(move || timecodes(&n, secs)))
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
            "{name}: {} pictures, {same} of {} the same timecode, distance us p50 {} p99 {} max {}",
            codes.len(),
            off.len(),
            at(50),
            at(99),
            at(100)
        );
    }
    Ok(())
}
