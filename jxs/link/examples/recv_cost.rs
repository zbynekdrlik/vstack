//! vstack#98: what the JPEG XS receive side costs per frame, to measure the receive-copy rework.
//!
//! `cargo run --release -p camera-box-jxs --features jxs --example recv_cost [cameras] [seconds]`
//!
//! Pre-encodes 30 distinct 1080p 4:2:2 frames at 8 bpp, then sends them at 30 fps to `cameras`
//! receivers (4 by default, like strih-pp) over loopback. Each receiver is polled by its own
//! thread the way OBS's jxs-source does (`poll(100 ms)`, then hand the frame on). The receivers run
//! the rig's 27 ms hold. It prints the process CPU per decoded frame with the sender's own
//! thread CPU taken out, and the frames each receiver decoded.

use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_box_jxs::jxs_link::{self, PacketHeader};
use camera_box_jxs::jxs_recv::{JxsReceiver, ReceiverConfig};
use svt_jpegxs_sys::{Encoder, EncoderSettings};

fn cpu_ms(who: libc::c_int) -> f64 {
    // SAFETY: a valid out-pointer.
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(who, &mut r) };
    let t = |v: libc::timeval| v.tv_sec as f64 * 1000.0 + v.tv_usec as f64 / 1000.0;
    t(r.ru_utime) + t(r.ru_stime)
}

/// CPU ms of this process's threads, summed by name (`jxs-recv`, `jxd-*`, ...), from /proc.
fn threads_ms() -> std::collections::BTreeMap<String, f64> {
    let mut out = std::collections::BTreeMap::new();
    // SAFETY: plain call.
    let tick = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    for e in std::fs::read_dir("/proc/self/task")
        .into_iter()
        .flatten()
        .flatten()
    {
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        let Some(close) = stat.rfind(')') else {
            continue;
        };
        let name = stat[stat.find('(').unwrap_or(0) + 1..close].to_string();
        let f: Vec<&str> = stat[close + 2..].split(' ').collect();
        let (u, k): (f64, f64) = (f[11].parse().unwrap_or(0.0), f[12].parse().unwrap_or(0.0));
        let key = name.split('-').next().unwrap_or("").to_string()
            + name.split('-').nth(1).map_or("", |_| "-*");
        *out.entry(key).or_insert(0.0) += (u + k) * 1000.0 / tick;
    }
    out
}

/// The datagrams of one encoded frame, its timecode left to the sender.
fn encode_frames(n: usize) -> Vec<Vec<(PacketHeader, Vec<u8>)>> {
    let mut s = EncoderSettings::issue_1387(1920, 1080);
    s.bpp_numerator = 8;
    let mut enc = Encoder::open(s).expect("encoder");
    (0..n)
        .map(|k| {
            let (y, u, v) = enc.planes_mut().planes_mut();
            for (i, b) in y.iter_mut().enumerate() {
                *b = ((i % 1920) as u32 * 7 + (i / 1920) as u32 * 3 + k as u32 * 11) as u8;
            }
            u.iter_mut()
                .enumerate()
                .for_each(|(i, b)| *b = (i * 5 + k) as u8);
            v.iter_mut()
                .enumerate()
                .for_each(|(i, b)| *b = (i * 3 + k * 2) as u8);
            let mut packets = Vec::new();
            enc.encode_frame(|_, b, _| packets.push(b.to_vec()))
                .expect("encode");
            let count = packets.len() as u8;
            packets
                .into_iter()
                .enumerate()
                .map(|(i, p)| {
                    (
                        PacketHeader {
                            camera_id: 1,
                            timecode_100ns: 0,
                            slice_index: i as u8,
                            slice_count: count,
                            offset: 0,
                            slice_len: 0,
                        },
                        p,
                    )
                })
                .collect()
        })
        .collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let cameras: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(4);
    let seconds: u64 = args.next().and_then(|a| a.parse().ok()).unwrap_or(20);
    let frames = Arc::new(encode_frames(30));
    let bytes: usize = frames[0].iter().map(|(_, p)| p.len()).sum();
    println!(
        "recv_cost: {cameras} cameras, {seconds} s, 1080p 4:2:2 8 bpp ({bytes} bytes a frame)"
    );

    // RECV_COST_SMALL=1: every receiver decodes to half the width and height (vstack#175)
    let small = std::env::var("RECV_COST_SMALL").is_ok_and(|v| v == "1");
    println!("decoded in {} size", if small { "half" } else { "full" });
    let stop = Arc::new(AtomicBool::new(false));
    let mut targets = Vec::new();
    let mut pollers = Vec::new();
    let decoded: Vec<Arc<AtomicU64>> = (0..cameras).map(|_| Arc::new(AtomicU64::new(0))).collect();
    for (cam, decoded) in decoded.iter().enumerate() {
        let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().unwrap());
        cfg.hold_ms = 27;
        let mut rx = JxsReceiver::bind(cfg).expect("bind");
        rx.set_small(small);
        targets.push(rx.local_addr().unwrap());
        let (stop, count) = (Arc::clone(&stop), Arc::clone(decoded));
        pollers.push(
            std::thread::Builder::new()
                .name(format!("poll-{cam}"))
                .spawn(move || {
                    let mut sink = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        if let Ok(Some(f)) = rx.poll(Duration::from_millis(100)) {
                            // OBS copies the planes on: touch them so the frame is really read
                            sink = sink.wrapping_add(f.planes.y()[0] as u64);
                            count.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    sink
                })
                .unwrap(),
        );
    }

    // RECV_COST_JUMBO=1: 8972-byte datagrams (vstack#58) instead of 1472
    let size = if std::env::var("RECV_COST_JUMBO").is_ok_and(|v| v == "1") {
        jxs_link::DatagramSize::JUMBO
    } else {
        jxs_link::DatagramSize::DEFAULT
    };
    println!("datagrams of {} bytes", size.bytes());
    // one sender thread a camera (one thread cannot push 4 x 240 MB/s of 1472-byte datagrams)
    let sender_cpu = Arc::new(AtomicU64::new(0));
    let senders: Vec<_> = targets
        .iter()
        .map(|to| {
            let (stop, frames, sender_cpu, to) = (
                Arc::clone(&stop),
                Arc::clone(&frames),
                Arc::clone(&sender_cpu),
                *to,
            );
            std::thread::Builder::new()
                .name("send".into())
                .spawn(move || {
                    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
                    let start = Instant::now();
                    let mut buf = Vec::new();
                    let mut n: u64 = 0;
                    while !stop.load(Ordering::Relaxed) {
                        let due = start + Duration::from_nanos(n * 1_000_000_000 / 30);
                        if let Some(wait) = due.checked_duration_since(Instant::now()) {
                            std::thread::sleep(wait);
                        }
                        let tc = 1_000_000 + n * 333_333;
                        for (h, p) in &frames[(n % 30) as usize] {
                            let h = PacketHeader {
                                timecode_100ns: tc,
                                ..*h
                            };
                            jxs_link::build_slice_datagrams_sized(size, h, p, &mut buf).unwrap();
                            for d in buf.chunks(size.bytes()) {
                                let _ = tx.send_to(d, to);
                            }
                        }
                        n += 1;
                    }
                    sender_cpu.fetch_add(
                        (cpu_ms(libc::RUSAGE_THREAD) * 1000.0) as u64,
                        Ordering::Relaxed,
                    );
                })
                .unwrap()
        })
        .collect();

    // warm up, then measure
    std::thread::sleep(Duration::from_secs(2));
    let th0 = threads_ms();
    let (cpu0, f0) = (
        cpu_ms(libc::RUSAGE_SELF),
        decoded
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .sum::<u64>(),
    );
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_secs(seconds));
    let (cpu1, f1) = (
        cpu_ms(libc::RUSAGE_SELF),
        decoded
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .sum::<u64>(),
    );
    let th1 = threads_ms();
    let wall = t0.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    for s in senders {
        s.join().unwrap();
    }
    for p in pollers {
        let _ = p.join();
    }
    // the sender's share over the measured window, from its whole run's rate
    let sender_ms = sender_cpu.load(Ordering::Relaxed) as f64 / 1000.0;
    let sender_share = sender_ms * wall / (wall + 2.0);
    let frames = (f1 - f0) as f64;
    let recv_ms = cpu1 - cpu0 - sender_share;
    println!(
        "decoded {frames:.0} frames in {wall:.1} s ({:.1} fps a camera); receive side {:.2} ms CPU a frame ({:.0} % of a core for {cameras} cameras); sender {:.0} ms",
        frames / wall / cameras as f64,
        recv_ms / frames,
        recv_ms / wall / 10.0,
        sender_share,
    );
    let mut line = String::from("per thread, ms CPU a frame:");
    for (name, ms) in &th1 {
        let d = ms - th0.get(name).copied().unwrap_or(0.0);
        if d > 0.0 {
            line.push_str(&format!(" {name}={:.2}", d / frames));
        }
    }
    println!("{line}");
}
