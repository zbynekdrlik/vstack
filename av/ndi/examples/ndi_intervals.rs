//! vstack#130: how evenly a source sends. Counts the gaps between a source's pictures by their
//! own timecodes (what the sender did) and by their arrival (what the network and the SDK added).
//!
//! `cargo run --release -p av-ndi --example ndi_intervals -- "<NDI name>" [secs]`

use av_ndi::ndi::NdiReceiver;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

fn show(what: &str, gaps_us: &[i64]) {
    let mut bins: BTreeMap<i64, usize> = BTreeMap::new();
    for g in gaps_us {
        *bins.entry(g / 2000 * 2).or_default() += 1;
    }
    println!("{what} gaps, ms: count {bins:?}");
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let name = args.next().expect("usage: ndi_intervals <NDI name> [secs]");
    let secs: u64 = args.next().map(|a| a.parse()).transpose()?.unwrap_or(20);
    let mut rx = NdiReceiver::connect(&name, 10)?;
    let settle = Instant::now();
    while settle.elapsed() < Duration::from_secs(2) {
        rx.capture_frame(100)?;
    }
    let (mut sent, mut arrived) = (Vec::new(), Vec::new());
    let mut last: Option<(i64, Instant)> = None;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        if let Some(f) = rx.capture_frame(100)? {
            let now = Instant::now();
            if let Some((timecode, at)) = last {
                sent.push((f.timecode_100ns - timecode) / 10);
                arrived.push(now.duration_since(at).as_micros() as i64);
            }
            last = Some((f.timecode_100ns, now));
        }
    }
    println!("{name}: {:.2} pictures/s", sent.len() as f64 / secs as f64);
    show("sent", &sent);
    show("arrival", &arrived);
    Ok(())
}
