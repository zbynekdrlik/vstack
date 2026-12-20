//! What one copy into the tap costs on this box, without a grabber: 1080p YUYV pictures offered at
//! 30 fps for N seconds (default 20) on a socket of its own, to a reader started beside it:
//! `tap_cost /tmp/t.sock 20 & frame-tap-read --socket /tmp/t.sock --seconds 18`.
//! Four source buffers in turn, as V4L2 hands them out, so the source is not in the cache.

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use frame_tap::{monotonic_ns, Offer, Publisher, SourceFrame};
    use std::time::{Duration, Instant};

    const STRIDE: usize = 1920 * 2;
    let mut args = std::env::args().skip(1);
    let socket = args.next().ok_or("usage: tap_cost SOCKET [SECONDS]")?;
    let seconds: u32 = args.next().map_or(Ok(20), |s| s.parse())?;
    let buffers: Vec<Vec<u8>> = (0..4).map(|b| vec![b; STRIDE * 1080]).collect();
    let mut tap = Publisher::bind(&socket, 1920, 1080, None)?;
    let mut us = Vec::new();
    let start = Instant::now();
    for n in 0..seconds * 30 {
        let due = start + Duration::from_nanos(u64::from(n) * 1_000_000_000 / 30);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let from = Instant::now();
        let offer = tap.offer(&SourceFrame {
            yuyv: &buffers[n as usize % 4],
            stride: STRIDE,
            v4l2_sequence: n * 2,
            capture_mono_ns: monotonic_ns(),
            repeat: false,
            content_hash: 0,
        });
        if matches!(offer, Offer::Published(_)) {
            us.push(from.elapsed().as_micros() as u64);
        }
    }
    us.sort_unstable();
    let at = |p: usize| us.get(us.len() * p / 100).copied().unwrap_or(0);
    println!(
        "copies={} us p50={} p99={} max={}",
        us.len(),
        at(50),
        at(99),
        us.last().copied().unwrap_or(0)
    );
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("the frame tap is Linux only");
}
