//! vstack#38: the resend bench. The REAL sender (`JxsSender::start_link`, the SVT encoder, the
//! pace, the resend ring) and the REAL receiver (`JxsReceiver`, its hold, the decoder) talk
//! through a loopback relay that drops what a [`Scenario`] says: bursts of consecutive datagrams
//! (data and FEC parity, in sending order) in chosen frames, the receiver's first requests, or
//! the first resends. A 1080p 4:2:2 picture at 8 bpp goes in every 1/30 s.
//!
//! The decode speed here is the test machine's, not a stream box's: the catch-up times prove the
//! mechanism, not the box's numbers.

use std::collections::{HashMap, HashSet};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::jxs_link::{self, PacketHeader};
use crate::jxs_recv::{JxsReceiver, ReceiverConfig};
use crate::jxs_send::{BppMode, JxsFrame, JxsSender, LinkConfig, SenderOptions};

/// What one run drops and how the link is set up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scenario {
    /// The receiver's reserve (0 = off: today's path, and the sender keeps nothing).
    pub hold_ms: u32,
    /// Consecutive datagrams dropped in each hit frame.
    pub burst: usize,
    /// Where the burst starts in the frame's sending order (data and parity counted).
    pub at: usize,
    /// Consecutive frames hit per event.
    pub frames_hit: usize,
    /// Frames from one event to the next.
    pub every: usize,
    /// Events in the run.
    pub events: usize,
    /// The first requests about each hit frame that the relay drops.
    pub drop_requests: usize,
    /// The first resent datagrams of each hit frame that the relay drops.
    pub drop_resends: usize,
    /// The picture (the sweep: 1920x1080; the CI test is smaller, a GitHub runner cannot encode
    /// and decode 1080p live with the relay beside it).
    pub width: u32,
    pub height: u32,
}

impl Scenario {
    pub fn new(hold_ms: u32, burst: usize) -> Self {
        Self {
            hold_ms,
            burst,
            at: 300,
            frames_hit: 1,
            every: 15,
            events: 8,
            drop_requests: 0,
            drop_resends: 0,
            width: 1920,
            height: 1080,
        }
    }
}

/// What the run showed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    /// The relay's granted receive buffer (bytes; the kernel doubles the request).
    pub relay_rcvbuf: i64,
    pub frames: u64,
    pub hit_frames: u64,
    /// Hit frames that came out whole (every lost datagram recovered).
    pub hit_whole: u64,
    /// Frames NOT hit that came out with a concealed slice (a resend damaged a later picture).
    pub clean_damaged: u64,
    pub lost_slices: u64,
    pub dropped_datagrams: u64,
    pub dropped_requests: u64,
    pub dropped_resends: u64,
    pub hold: Option<jxs_link::HoldCounts>,
    /// The sender's resends over the run (its status windows).
    pub resent: u64,
    pub resend_capped: u64,
    pub resend_missed: u64,
    pub dropped_busy: u64,
    /// First datagram -> decoded (ms): frames not hit (p50, max), hit frames (p99, max).
    pub clean_p50_ms: f64,
    pub clean_max_ms: f64,
    pub hit_p99_ms: f64,
    pub hit_max_ms: f64,
}

/// The relay's loss plan and what it did.
struct Plan {
    s: Scenario,
    /// Timecode -> frame index (in first-seen order), its datagrams seen so far (sending order),
    /// the (slice, offset) keys already through or dropped, requests and resends dropped.
    frames: HashMap<u64, Frame>,
    next_index: usize,
    hit: HashSet<u64>,
    dropped: u64,
    dropped_requests: u64,
    dropped_resends: u64,
}

#[derive(Default)]
struct Frame {
    index: usize,
    seq: usize,
    seen: HashSet<(u8, u16, u8)>,
    requests_dropped: usize,
    resends_dropped: usize,
}

/// Frames before the first event (the decoder opens, the pace settles).
const WARMUP_FRAMES: usize = 20;

impl Plan {
    fn is_hit(&self, index: usize) -> bool {
        if index < WARMUP_FRAMES {
            return false;
        }
        let k = index - WARMUP_FRAMES;
        k / self.s.every < self.s.events && k % self.s.every < self.s.frames_hit
    }

    /// Whether the relay passes a datagram from the sender.
    fn pass_down(&mut self, d: &[u8]) -> bool {
        let magic = d[0];
        if magic != jxs_link::MAGIC && magic != jxs_link::fec::FEC_MAGIC {
            return true;
        }
        let mut h = [0u8; jxs_link::HEADER_LEN];
        if d.len() < h.len() {
            return true;
        }
        h.copy_from_slice(&d[..jxs_link::HEADER_LEN]);
        h[0] = jxs_link::MAGIC;
        let Ok(p) = PacketHeader::decode(&h) else {
            return true;
        };
        let next = self.next_index;
        let index = self
            .frames
            .entry(p.timecode_100ns)
            .or_insert_with(|| Frame {
                index: next,
                ..Frame::default()
            })
            .index;
        if index == next {
            self.next_index += 1;
        }
        let hit = self.is_hit(index);
        let f = self
            .frames
            .get_mut(&p.timecode_100ns)
            .expect("just inserted");
        let key = (p.slice_index, p.offset, magic);
        if !f.seen.insert(key) {
            // a resend (the original went through or was dropped before)
            if hit && f.resends_dropped < self.s.drop_resends {
                f.resends_dropped += 1;
                self.dropped_resends += 1;
                return false;
            }
            return true;
        }
        let seq = f.seq;
        f.seq += 1;
        if hit {
            self.hit.insert(p.timecode_100ns);
            if (self.s.at..self.s.at + self.s.burst).contains(&seq) {
                self.dropped += 1;
                return false;
            }
        }
        true
    }

    /// Whether the relay passes a datagram from the receiver.
    fn pass_up(&mut self, d: &[u8]) -> bool {
        let Ok(r) = jxs_link::resend::ResendRequest::decode(d) else {
            return true;
        };
        let Some(f) = self.frames.get_mut(&r.timecode_100ns) else {
            return true;
        };
        if self.hit.contains(&r.timecode_100ns) && f.requests_dropped < self.s.drop_requests {
            f.requests_dropped += 1;
            self.dropped_requests += 1;
            return false;
        }
        true
    }
}

fn ms_100ns(v: i64) -> f64 {
    v as f64 / 10_000.0
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    jxs_link::recv_stats::percentile(sorted, p).unwrap_or(0.0)
}

/// Run one scenario for `frames` pictures; `Err` names what could not be set up.
pub fn run(s: Scenario, frames: usize) -> Result<Outcome, String> {
    let io = |e: std::io::Error| e.to_string();
    let mut cfg = ReceiverConfig::new("127.0.0.1:0".parse().expect("addr"));
    cfg.hold_ms = s.hold_ms;
    let mut rx = JxsReceiver::bind(cfg).map_err(io)?;
    let rx_addr = rx.local_addr().map_err(io)?;
    // the relay: `up` faces the sender, `down` the receiver
    let up = UdpSocket::bind("127.0.0.1:0").map_err(io)?;
    let down = UdpSocket::bind("127.0.0.1:0").map_err(io)?;
    for sock in [&up, &down] {
        sock.set_read_timeout(Some(Duration::from_millis(20)))
            .map_err(io)?;
        // a frame's bursts arrive at loopback speed: the relay must never be the loss
        crate::jxs_send::set_int_opt(
            std::os::fd::AsRawFd::as_raw_fd(sock),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            8 << 20,
        );
    }
    let up_addr = up.local_addr().map_err(io)?;
    let plan = Arc::new(Mutex::new(Plan {
        s,
        frames: HashMap::new(),
        next_index: 0,
        hit: HashSet::new(),
        dropped: 0,
        dropped_requests: 0,
        dropped_resends: 0,
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let sender_addr = Arc::new(Mutex::new(None));
    let relay_down = {
        let (up, down, plan, stop, sender_addr) = (
            up.try_clone().map_err(io)?,
            down.try_clone().map_err(io)?,
            Arc::clone(&plan),
            Arc::clone(&stop),
            Arc::clone(&sender_addr),
        );
        std::thread::spawn(move || {
            let mut b = vec![0u8; 65536];
            while !stop.load(Ordering::Relaxed) {
                let Ok((n, from)) = up.recv_from(&mut b) else {
                    continue;
                };
                *sender_addr.lock().unwrap() = Some(from);
                if plan.lock().unwrap().pass_down(&b[..n]) {
                    let _ = down.send_to(&b[..n], rx_addr);
                }
            }
        })
    };
    let relay_up = {
        let (up, down, plan, stop, sender_addr) = (
            up.try_clone().map_err(io)?,
            down.try_clone().map_err(io)?,
            Arc::clone(&plan),
            Arc::clone(&stop),
            Arc::clone(&sender_addr),
        );
        std::thread::spawn(move || {
            let mut b = vec![0u8; 65536];
            while !stop.load(Ordering::Relaxed) {
                let Ok((n, _)) = down.recv_from(&mut b) else {
                    continue;
                };
                let to = *sender_addr.lock().unwrap();
                if let Some(to) = to {
                    if plan.lock().unwrap().pass_up(&b[..n]) {
                        let _ = up.send_to(&b[..n], to);
                    }
                }
            }
        })
    };
    // the receiver, polled on its own thread like the OBS source does
    type Got = (u64, u32, f64);
    let got: Arc<Mutex<Vec<Got>>> = Arc::new(Mutex::new(Vec::new()));
    let receiver = {
        let (got, stop) = (Arc::clone(&got), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(Some(f)) = rx.poll(Duration::from_millis(20)) {
                    got.lock().unwrap().push((
                        f.timecode_100ns,
                        f.lost_slices,
                        ms_100ns(f.decoded_at_100ns - f.first_arrival_100ns),
                    ));
                }
            }
            rx.hold_counts()
        })
    };
    let opts = SenderOptions::new(BppMode::Fixed(8), None).with_resend(s.hold_ms, 0);
    let tx = JxsSender::start_link(LinkConfig {
        target: up_addr.to_string(),
        camera_id: 100,
        cores: Vec::new(),
        opts,
        egress_mark: false,
    })?;
    let (w, h) = (s.width, s.height);
    let picture: Vec<u8> = (0..w * h * 2).map(|i| (i % 251) as u8).collect();
    let t0 = Instant::now();
    let tc0 = 1_764_460_800 * 10_000_000;
    let mut windows = Vec::new();
    for k in 0..frames as i64 {
        let due = t0 + Duration::from_nanos(k as u64 * 1_000_000_000 / jxs_link::JXS_FPS);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        tx.offer(&JxsFrame {
            data: &picture,
            width: w,
            height: h,
            stride: w * 2,
            yuyv: true,
            timecode_100ns: tc0 + k * 10_000_000 / jxs_link::JXS_FPS as i64,
            capture_realtime_100ns: 0,
            emit_fps: jxs_link::JXS_FPS as u32,
            signal: None,
        });
        if let Some((_, win)) = tx.take_window() {
            windows.push(win);
        }
    }
    // the last frames drain, then the last window
    std::thread::sleep(Duration::from_millis(300 + s.hold_ms as u64));
    let dropped_busy = tx.dropped_busy();
    let end = Instant::now() + crate::jxs_send::STATUS_PERIOD + Duration::from_secs(1);
    while Instant::now() < end {
        if let Some((_, win)) = tx.take_window() {
            windows.push(win);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(tx);
    stop.store(true, Ordering::Relaxed);
    let hold = receiver.join().map_err(|_| "receiver thread panicked")?;
    let _ = relay_down.join();
    let _ = relay_up.join();

    let plan = plan.lock().unwrap();
    let got = got.lock().unwrap();
    let mut o = Outcome {
        relay_rcvbuf: crate::jxs_send::get_int_opt(
            std::os::fd::AsRawFd::as_raw_fd(&up),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
        ),
        dropped_datagrams: plan.dropped,
        dropped_requests: plan.dropped_requests,
        dropped_resends: plan.dropped_resends,
        hold,
        dropped_busy,
        ..Outcome::default()
    };
    for w in &windows {
        if let Some(r) = w.resend {
            o.resent += r.resent;
            o.resend_capped += r.capped;
            o.resend_missed += r.missed;
        }
    }
    let (mut clean, mut hit) = (Vec::new(), Vec::new());
    for &(tc, lost, ms) in got.iter() {
        o.frames += 1;
        o.lost_slices += lost as u64;
        if plan.hit.contains(&tc) {
            o.hit_frames += 1;
            if lost == 0 {
                o.hit_whole += 1;
            }
            hit.push(ms);
        } else {
            if lost > 0 {
                o.clean_damaged += 1;
            }
            clean.push(ms);
        }
    }
    clean.sort_by(f64::total_cmp);
    hit.sort_by(f64::total_cmp);
    o.clean_p50_ms = pct(&clean, 50.0);
    o.clean_max_ms = clean.last().copied().unwrap_or(0.0);
    o.hit_p99_ms = pct(&hit, 99.0);
    o.hit_max_ms = hit.last().copied().unwrap_or(0.0);
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, so the two runs never share the CPU (each encodes and decodes 1080p live).
    /// R = 0 is today's path: the burst is concealed, nothing is asked or resent. A 33 ms
    /// reserve recovers the same bursts whole, and no later picture pays for it.
    /// A GitHub runner, instrumented for coverage on two cores, loses datagrams on loopback
    /// itself at 1920x544 (real losses beside the relay's); 640x352 at 8 bpp (~200 datagrams a
    /// frame) keeps up. The burst starts at datagram 40.
    const CI_PICTURE: (u32, u32, usize) = (640, 352, 40);

    #[test]
    fn a_33_ms_reserve_recovers_bursts_that_today_conceals() {
        let mut s = Scenario::new(0, 20);
        s.events = 3;
        (s.width, s.height, s.at) = CI_PICTURE;
        let o = run(s, 80).expect("run");
        assert!(o.relay_rcvbuf >= 1 << 20, "{o:?}");
        assert_eq!(o.hold, None);
        assert_eq!(o.hit_frames, 3, "{o:?}");
        assert_eq!(
            o.hit_whole, 0,
            "a 20-datagram burst is beyond the FEC: {o:?}"
        );
        assert_eq!((o.resent, o.dropped_requests), (0, 0), "{o:?}");
        assert_eq!(o.clean_damaged, 0, "{o:?}");

        let mut s = Scenario::new(33, 20);
        s.events = 3;
        (s.width, s.height, s.at) = CI_PICTURE;
        let o = run(s, 80).expect("run");
        let h = o.hold.expect("held");
        assert_eq!(o.hit_frames, 3, "{o:?}");
        assert_eq!(o.hit_whole, 3, "{o:?}");
        assert_eq!(h.too_late, 0, "{o:?}");
        // the relay dropped 18 data datagrams (and 2 parity) per frame: exactly those came back
        assert_eq!(h.recovered, 3 * 18, "only what the relay dropped: {o:?}");
        assert_eq!((o.clean_damaged, o.dropped_busy), (0, 0), "{o:?}");
        assert_eq!(o.resend_capped, 0, "{o:?}");
        // One resend per dropped datagram, unless a resend came after the hold's re-ask (a slow
        // run, e.g. under coverage instrumentation): the repeated round asks again and the
        // sender resends again. The recovered count above stays exact either way.
        if h.repeated == 0 {
            assert_eq!(o.resent, 3 * 18, "{o:?}");
        } else {
            assert!(o.resent > 3 * 18, "a repeated round resends again: {o:?}");
        }
    }
}
