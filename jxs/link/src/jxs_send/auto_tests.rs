//! Issue 1387: the automatic bpp's socket round trip and its end-to-end run through the real
//! encoder (split out of the parent module's tests to keep it under its size budget).

use super::*;
use std::net::UdpSocket;

/// The status line's `handoff_age_ms` is the frame timecode's age on the wall clock when the
/// capture thread hands the frame over, for every grid frame (a busy-dropped one too), and the
/// window starts over after each status line.
#[cfg(feature = "jxs")]
#[test]
fn the_handoff_age_is_measured_on_the_wall_clock_at_the_hand_off() {
    let (h, _ready) = JxsHandoff::unstarted();
    let _spare = h.hold_spare(2);
    let frame = vec![1u8; 64 * 8 * 2];
    let now = crate::jxs_recv::realtime_100ns();
    // on the 30 fps grid (emit 30), 20 ms and 40 ms old
    for age_ms in [20i64, 40, 30] {
        h.offer(&JxsFrame {
            data: &frame,
            width: 64,
            height: 8,
            stride: 128,
            yuyv: true,
            timecode_100ns: now - age_ms * 10_000,
            capture_realtime_100ns: now - (age_ms - 5) * 10_000,
            emit_fps: 30,
            signal: None,
        });
    }
    assert_eq!(h.dropped_busy(), 1, "the third frame found no free picture");
    let mut w = jxs_link::SendWindow::default();
    h.stats.drain_into(&mut w);
    let (avg, lo, hi) = w.handoff_age.avg_min_max_ms().expect("three samples");
    assert_eq!(
        w.handoff_age.count, 3,
        "the busy-dropped frame is measured too"
    );
    // the offers ran after `now` (a loaded runner may add tens of ms: a loose upper bound)
    assert!((20.0..70.0).contains(&lo), "{lo}");
    assert!((40.0..90.0).contains(&hi), "{hi}");
    assert!((30.0..80.0).contains(&avg), "{avg}");
    // each capture instant lies 5 ms after its timecode and both ages read the same clock
    // sample: the difference is exact, whatever the runner's load
    let (cavg, clo, chi) = w.capture_age.avg_min_max_ms().expect("three samples");
    assert_eq!(w.capture_age.count, 3);
    assert!((avg - cavg - 5.0).abs() < 1e-6, "{avg} vs {cavg}");
    assert!((lo - clo - 5.0).abs() < 1e-6 && (hi - chi - 5.0).abs() < 1e-6);
    let line = w.status_line();
    assert!(line.contains(" handoff_age_ms_avg/min/max="), "{line}");
    assert!(line.contains(" capture_age_ms_avg/min/max="), "{line}");
    let mut again = jxs_link::SendWindow::default();
    h.stats.drain_into(&mut again);
    assert_eq!(
        (again.handoff_age.count, again.capture_age.count),
        (0, 0),
        "a fresh window"
    );
    // an unknown capture instant (0) adds no capture sample
    h.offer(&JxsFrame {
        data: &frame,
        width: 64,
        height: 8,
        stride: 128,
        yuyv: true,
        timecode_100ns: now,
        capture_realtime_100ns: 0,
        emit_fps: 30,
        signal: None,
    });
    h.stats.drain_into(&mut again);
    assert_eq!((again.handoff_age.count, again.capture_age.count), (1, 0));
}

/// A receiver that is not listening answers with ICMP "port unreachable", which the connected
/// socket reports to whichever call comes first. When the report reader consumes it, it still
/// reaches `send_errors` through `take_read_errors` (review round 1).
#[test]
fn a_dead_receivers_refusal_consumed_by_the_report_reader_is_still_a_send_error() {
    let gone = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = gone.local_addr().unwrap().port();
    drop(gone);
    let tx = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
    assert_eq!(tx.send_slice(&[0x4A; 64]), 0, "the first send goes out");
    let start = std::time::Instant::now();
    let mut errors = 0;
    let mut resent = 0;
    while errors == 0 && start.elapsed() < std::time::Duration::from_secs(3) {
        assert_eq!(tx.take_report(5), None);
        errors = tx.take_read_errors();
        // the kernel rate-limits ICMP (parallel tests hit dead ports too): send again now and
        // then for a fresh refusal; only the READ path is counted here
        if errors == 0 && start.elapsed() > std::time::Duration::from_millis(500 * (resent + 1)) {
            let _ = tx.send_slice(&[0x4A; 64]);
            resent += 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(errors >= 1, "the queued refusal was counted");
    assert_eq!(tx.take_read_errors(), 0, "and handed over once");
}

/// The receiver answers to the address the slices came from, from its listening socket; the
/// sender's connected socket takes it, ignores other cameras and garbage, and never blocks.
#[test]
fn a_receiver_report_reaches_the_sender_through_its_connected_socket() {
    let mut rx = crate::jxs_recv::JxsRecvSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    rx.set_timeout(Some(std::time::Duration::from_millis(500)))
        .unwrap();
    let port = rx.local_addr().unwrap().port();
    let tx = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
    assert_eq!(
        tx.take_report(5),
        None,
        "nothing waiting: no block, no report"
    );
    tx.sock.send(&[0x4A; 20]).unwrap();
    let mut from = None;
    rx.recv_batch_from(|_, _, f| from = f).unwrap();
    let from = from.expect("the kernel names the source");
    assert_eq!(from, tx.sock.local_addr().unwrap());
    let report = |cam, seq| jxs_link::ReceiverReport {
        camera_id: cam,
        max_bpp: 0,
        seq,
        frames: 30,
        lost_slices: 0,
        late_frames: 0,
        decode_p99_us: 2_000,
        last_timecode_100ns: 42,
        ..Default::default()
    };
    rx.send_report(from, &report(5, 1)).unwrap();
    rx.send_report(from, &report(9, 2)).unwrap(); // another camera
    rx.send_report(from, &report(5, 3)).unwrap();
    // the reports are on loopback already; read until the newest is in (bounded)
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut got = None;
    while got.is_none() && std::time::Instant::now() < deadline {
        got = tx.take_report(5);
    }
    assert_eq!(got, Some(report(5, 3)), "the newest one of this camera");
    assert_eq!(tx.take_report(5), None, "drained");
    // a stranger cannot reach the connected socket
    let stranger = UdpSocket::bind("127.0.0.1:0").unwrap();
    stranger
        .send_to(&report(5, 4).encode().unwrap(), from)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(tx.take_report(5), None);
}

/// The whole auto-bpp loop through the real encoder: a receiver that reports clean seconds
/// makes the sender climb from 4 to 5 bpp, a receiver loss brings it back to 4; every frame
/// handed over arrives whole, so no bpp change costs a frame.
#[cfg(feature = "jxs")]
#[test]
fn the_auto_bpp_climbs_on_clean_reports_and_falls_on_a_loss_without_losing_a_frame() {
    climb_and_fall_without_losing_a_frame(std::time::Duration::ZERO);
}

/// vstack#97 (PP, 19.12.2026): on a loaded camera an encoder session took 50-120 ms to open, and
/// it opened and closed on the threads that feed and send the frames, so a bpp step held the
/// frames behind it: some were dropped busy, the next ones went out too late. A step costs no frame
/// however long the library takes.
#[cfg(feature = "jxs")]
#[test]
fn a_slow_session_open_and_close_hold_no_frame() {
    climb_and_fall_without_losing_a_frame(std::time::Duration::from_millis(300));
}

/// The run of the two tests above; every session open and close takes `stall` longer.
#[cfg(feature = "jxs")]
fn climb_and_fall_without_losing_a_frame(stall: std::time::Duration) {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};
    let mut rx = crate::jxs_recv::JxsRecvSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    rx.set_timeout(Some(Duration::from_millis(10))).unwrap();
    let port = rx.local_addr().unwrap().port();
    let (mut h, ready_rx) = JxsHandoff::unstarted();
    let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
    let mut cfg = crate::jxs_auto_bpp::AutoBppConfig::new(4, 5);
    cfg.up_after_s = 1;
    // a debug build: the encode-time rule is not what this test drives
    cfg.up_headroom = 100.0;
    cfg.down_fraction = 100.0;
    let opts = SenderOptions {
        auto_config: Some(cfg),
        session_stall: stall,
        ..SenderOptions::new(BppMode::Auto { min: 4, max: 5 }, None)
    };
    assert!(h.start_threads(ready_rx, socket, 5, vec![0, 1], opts));
    let (w, ht) = (256u32, 64u32);
    let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i * 7 % 251) as u8).collect();
    let packets = jxs_link::packets_per_frame(ht);
    // per frame timecode: (datagrams, codestream bytes)
    let mut frames: BTreeMap<u64, (u32, usize)> = BTreeMap::new();
    let mut handed = Vec::new();
    let start = Instant::now();
    let mut next_frame = start;
    let mut last_report = start;
    let mut seq = 0u32;
    let mut lossy_from: Option<Instant> = None;
    let mut sender: Option<std::net::SocketAddr> = None;
    let t0 = 1_761_730_000i64 * 10_000_000;
    let mut k = 0i64;
    while start.elapsed() < Duration::from_secs(8) {
        if Instant::now() >= next_frame {
            let tc = t0 + k * 10_000_000 / 30;
            h.offer(&JxsFrame {
                data: &frame,
                width: w,
                height: ht,
                stride: w * 2,
                yuyv: true,
                timecode_100ns: tc,
                capture_realtime_100ns: 0,
                emit_fps: 30,
                signal: None,
            });
            handed.push(tc as u64);
            k += 1;
            next_frame += Duration::from_millis(33);
        }
        rx.recv_batch_from(|d, _, from| {
            if d[0] == jxs_link::fec::FEC_MAGIC {
                return;
            }
            let hd = jxs_link::PacketHeader::decode(d).unwrap();
            sender = from;
            let e = frames.entry(hd.timecode_100ns).or_insert((0, 0));
            e.0 += 1;
            e.1 += d.len() - jxs_link::HEADER_LEN;
        })
        .unwrap();
        // the first time a frame of 5 bpp is seen, start reporting a loss
        let at5 = frames.values().any(|&(_, b)| b > 9_000);
        if at5 && lossy_from.is_none() {
            lossy_from = Some(Instant::now() + Duration::from_millis(1500));
        }
        if last_report.elapsed() >= Duration::from_millis(200) {
            if let Some(to) = sender {
                let lost = lossy_from.is_some_and(|t| Instant::now() >= t);
                let r = jxs_link::ReceiverReport {
                    camera_id: 5,
                    max_bpp: 0,
                    seq,
                    frames: 6,
                    lost_slices: lost as u32,
                    late_frames: 0,
                    decode_p99_us: 500,
                    last_timecode_100ns: frames.keys().next_back().copied().unwrap_or(0),
                    ..Default::default()
                };
                rx.send_report(to, &r).unwrap();
                seq += 1;
            }
            last_report = Instant::now();
        }
    }
    drop(h);
    // drain what is still on the wire
    for _ in 0..20 {
        rx.recv_batch_from(|d, _, _| {
            if d[0] == jxs_link::fec::FEC_MAGIC {
                return;
            }
            let hd = jxs_link::PacketHeader::decode(d).unwrap();
            let e = frames.entry(hd.timecode_100ns).or_insert((0, 0));
            e.0 += 1;
            e.1 += d.len() - jxs_link::HEADER_LEN;
        })
        .unwrap();
    }
    // 4 bpp of 256x64 = 8192 bytes, 5 bpp = 10240 (constant bit rate)
    let sizes: Vec<usize> = frames.values().map(|&(_, b)| b).collect();
    let first5 = sizes
        .iter()
        .position(|&b| b > 9_000)
        .expect("climbed to 5 bpp");
    assert!(sizes[..first5].iter().all(|&b| b < 9_000), "4 bpp first");
    let back4 = sizes[first5..]
        .iter()
        .position(|&b| b < 9_000)
        .expect("fell back to 4 bpp on the loss");
    assert!(back4 > 0);
    // every frame handed over arrived, whole (no frame lost at either swap)
    assert_eq!(
        frames.keys().copied().collect::<Vec<_>>(),
        handed,
        "every frame on the wire"
    );
    let datagrams_ok = frames.values().all(|&(n, _)| n >= packets);
    assert!(datagrams_ok, "every frame whole");
}

/// Issue 1387 (owner 29.10.2026, no hand-set pace): the sender paces to the link the receiver names
/// in its report, through the real packet thread. The loopback has no link speed (the sender's own
/// link is unknown), so a 1000 Mb/s receiver link is slower: the small test frame is spread over
/// 80 % of its interval (vstack #18, #23), far under 900, at the schedule's 100 Mb/s floor; the status
/// window names the source and both links.
#[cfg(feature = "jxs")]
#[test]
fn the_sender_paces_to_the_link_the_receivers_report_names() {
    use std::time::{Duration, Instant};
    let mut rx = crate::jxs_recv::JxsRecvSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    rx.set_timeout(Some(Duration::from_millis(10))).unwrap();
    let port = rx.local_addr().unwrap().port();
    let (mut h, ready_rx) = JxsHandoff::unstarted();
    let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
    let opts = SenderOptions::new(BppMode::Fixed(4), None);
    assert!(h.start_threads(ready_rx, socket, 5, vec![0, 1], opts));
    let (w, ht) = (256u32, 64u32);
    let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i * 7 % 251) as u8).collect();
    let start = Instant::now();
    let mut next_frame = start;
    let mut last_report = start;
    let mut seq = 0u32;
    let mut sender: Option<std::net::SocketAddr> = None;
    let t0 = 1_761_730_000i64 * 10_000_000;
    let mut k = 0i64;
    let mut window = None;
    while start.elapsed() < Duration::from_secs(12) && window.is_none() {
        if Instant::now() >= next_frame {
            h.offer(&JxsFrame {
                data: &frame,
                width: w,
                height: ht,
                stride: w * 2,
                yuyv: true,
                timecode_100ns: t0 + k * 10_000_000 / 30,
                capture_realtime_100ns: 0,
                emit_fps: 30,
                signal: None,
            });
            k += 1;
            next_frame += Duration::from_millis(33);
        }
        rx.recv_batch_from(|_, _, from| sender = from).unwrap();
        if last_report.elapsed() >= Duration::from_millis(200) {
            if let Some(to) = sender {
                let r = jxs_link::ReceiverReport {
                    camera_id: 5,
                    seq,
                    frames: 6,
                    last_timecode_100ns: (t0 + k * 10_000_000 / 30) as u64,
                    link_mbps: 1000,
                    ..Default::default()
                };
                rx.send_report(to, &r).unwrap();
                seq += 1;
            }
            last_report = Instant::now();
        }
        window = h.take_window().map(|(_, w)| w);
    }
    let w = window.expect("a status window within 12 s");
    assert_eq!(
        (w.pace_mbps, w.pace_source, w.rx_link_mbps, w.own_link_mbps),
        // vstack #18: the 256x64 frame's spread is far under the 1 GbE link's 90 %: the schedule's
        // 100 Mb/s floor
        (100, jxs_link::pace_auto::PaceSource::FrameSpread, 1000, 0),
        "{}",
        w.status_line()
    );
    assert!(w.frames > 0, "{}", w.status_line());
}

/// vstack#121 review rounds 3 and 4: what the packet thread gives the pace, read back from the
/// status window. Three 960x540 frames at once on a fixed 100 Mb/s pace (~26 ms of wire each): the
/// third waits ~50 ms behind the paced sends of the two before, more than one interval, so the
/// sender is behind its own frames (`own_backlogged`). The reports name the newest timecode the
/// receiver got, and find that wait by the frames' own timecodes (`own_backlog_ms_max`, what
/// decides a held queue-only overuse). The same link fed one frame every 50 ms, its timecodes 3 s
/// on so that no report's 2 s window reaches back, never waits an interval. On loopback a paced
/// frame's send span is the time of the bytes that left on its pace, so the mean lateness the pace
/// records (`lateness_ms_avg`) stays near 0 in both.
#[cfg(feature = "jxs")]
#[test]
fn the_window_reads_the_waits_and_the_lateness_the_packet_thread_gives_the_pace() {
    use std::time::{Duration, Instant};
    let mut rx = crate::jxs_recv::JxsRecvSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    rx.set_timeout(Some(Duration::from_millis(5))).unwrap();
    let port = rx.local_addr().unwrap().port();
    let (mut h, ready_rx) = JxsHandoff::unstarted();
    let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
    let opts = SenderOptions::new(BppMode::Fixed(4), None).with_pace(100);
    assert!(h.start_threads(ready_rx, socket, 5, vec![0, 1], opts));
    let (w, ht) = (960u32, 540u32);
    let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i * 7 % 251) as u8).collect();
    let t0 = 1_761_730_000i64 * 10_000_000;
    let tc = |k: i64| t0 + k * 10_000_000 / 30;
    let offer = |h: &JxsHandoff, k: i64| {
        h.offer(&JxsFrame {
            data: &frame,
            width: w,
            height: ht,
            stride: w * 2,
            yuyv: true,
            timecode_100ns: tc(k),
            capture_realtime_100ns: 0,
            emit_fps: 30,
            signal: None,
        })
    };
    let start = Instant::now();
    let (mut next, mut last_report) = (start, start);
    let (mut k, mut seq) = (0i64, 0u32);
    let mut sender: Option<std::net::SocketAddr> = None;
    let mut newest = 0u64;
    let mut reports_from = 0u64;
    let mut windows = Vec::new();
    while start.elapsed() < Duration::from_secs(16) && windows.len() < 2 {
        let bursts = windows.is_empty();
        if Instant::now() >= next {
            if bursts {
                // bursts until 4.4 s: the first window (5 s) ends with its queue drained
                if start.elapsed() < Duration::from_millis(4_400) {
                    for _ in 0..3 {
                        offer(&h, k);
                        k += 1;
                    }
                }
                next += Duration::from_millis(200);
            } else {
                offer(&h, k);
                k += 1;
                next += Duration::from_millis(50);
            }
        }
        rx.recv_batch_from(|d, _, from| {
            sender = from;
            if d[0] != jxs_link::fec::FEC_MAGIC {
                let hd = jxs_link::PacketHeader::decode(d).unwrap();
                newest = newest.max(hd.timecode_100ns);
            }
        })
        .unwrap();
        // the bursts' reports end at 4.6 s, so each is judged before the first window ends; the
        // steady ones start with the steady frames
        let reporting = if bursts {
            start.elapsed() < Duration::from_millis(4_600)
        } else {
            newest >= reports_from
        };
        if reporting && last_report.elapsed() >= Duration::from_millis(200) {
            if let Some(to) = sender {
                let r = jxs_link::ReceiverReport {
                    camera_id: 5,
                    seq,
                    frames: 6,
                    last_timecode_100ns: newest,
                    ..Default::default()
                };
                rx.send_report(to, &r).unwrap();
                seq += 1;
            }
            last_report = Instant::now();
        }
        if let Some((_, win)) = h.take_window() {
            windows.push(win);
            next = Instant::now();
            k += 90;
            reports_from = tc(k) as u64;
        }
    }
    assert_eq!(windows.len(), 2, "two status windows within 16 s");
    let (burst, steady) = (windows[0], windows[1]);
    assert!(
        burst.reports > 0
            && burst.own_backlog_ms_max.is_some_and(|m| m > 33.4)
            && burst.own_backlogged > 0,
        "the third frame of a burst waits behind its own sender: {}",
        burst.status_line()
    );
    assert!(
        steady.reports > 0
            && steady.frames > 0
            && steady.own_backlog_ms_max.is_some_and(|m| m < 33.3)
            && steady.own_backlogged == 0,
        "a steady link never waits an interval: {}",
        steady.status_line()
    );
    // measured -0.01..0.15 ms; a late wake keeps at most half a burst of credit (~1 ms at
    // 100 Mb/s), so no frame reads much below 0
    for win in [burst, steady] {
        let late = win.lateness_ms_avg.expect("paced frames");
        assert!(
            (-1.5..5.0).contains(&late),
            "the pace records the span beyond the bytes that left: {}",
            win.status_line()
        );
    }
}

/// Review of vstack#97: on a paced link the packet thread may still be sending one frame when the
/// next ones are submitted (OBS ran late for a second and handed them over together). Their wait
/// for it is no codec time: the encoder is idle, so the quality climbs. Three 720p frames every
/// 180 ms take ~130 ms of wire at 100 Mb/s, and the second and third waited ~45 and ~90 ms.
#[cfg(feature = "jxs")]
#[test]
fn a_frame_waiting_for_the_paced_sends_of_the_one_before_is_no_encoder_load() {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};
    const CLIMBED: usize = 500_000; // a 720p frame is 460 800 bytes at 4 bpp, 576 000 at 5
    let mut rx = crate::jxs_recv::JxsRecvSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    rx.set_timeout(Some(Duration::from_millis(5))).unwrap();
    let port = rx.local_addr().unwrap().port();
    let (mut h, ready_rx) = JxsHandoff::unstarted();
    let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
    let mut cfg = crate::jxs_auto_bpp::AutoBppConfig::new(4, 5);
    cfg.up_after_s = 1;
    let opts = SenderOptions {
        auto_config: Some(cfg),
        ..SenderOptions::new(BppMode::Auto { min: 4, max: 5 }, None).with_pace(100)
    };
    assert!(h.start_threads(ready_rx, socket, 5, vec![0, 1], opts));
    let (w, ht) = (1280u32, 720u32);
    let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i * 7 % 251) as u8).collect();
    let t0 = 1_761_730_000i64 * 10_000_000;
    let start = Instant::now();
    let (mut next_burst, mut last_report) = (start, start);
    let (mut k, mut seq) = (0i64, 0u32);
    let mut sender: Option<std::net::SocketAddr> = None;
    let mut frames: BTreeMap<u64, usize> = BTreeMap::new();
    let climbed = |f: &BTreeMap<u64, usize>| f.values().any(|b| *b > CLIMBED);
    while start.elapsed() < Duration::from_secs(8) && !climbed(&frames) {
        if Instant::now() >= next_burst {
            for _ in 0..3 {
                h.offer(&JxsFrame {
                    data: &frame,
                    width: w,
                    height: ht,
                    stride: w * 2,
                    yuyv: true,
                    timecode_100ns: t0 + k * 10_000_000 / 30,
                    capture_realtime_100ns: 0,
                    emit_fps: 30,
                    signal: None,
                });
                k += 1;
            }
            next_burst += Duration::from_millis(180);
        }
        rx.recv_batch_from(|d, _, from| {
            sender = from;
            if d[0] != jxs_link::fec::FEC_MAGIC {
                let hd = jxs_link::PacketHeader::decode(d).unwrap();
                *frames.entry(hd.timecode_100ns).or_insert(0) += d.len() - jxs_link::HEADER_LEN;
            }
        })
        .unwrap();
        if last_report.elapsed() >= Duration::from_millis(200) {
            if let Some(to) = sender {
                let r = jxs_link::ReceiverReport {
                    camera_id: 5,
                    seq,
                    frames: 3,
                    last_timecode_100ns: frames.keys().next_back().copied().unwrap_or(0),
                    ..Default::default()
                };
                rx.send_report(to, &r).unwrap();
                seq += 1;
            }
            last_report = Instant::now();
        }
    }
    assert!(
        climbed(&frames),
        "an idle encoder never climbed from 4 bpp: {} frames, {} dropped busy",
        frames.len(),
        h.dropped_busy()
    );
}

/// Real frames through a real receiver (a smoke test of the report path the vstack #21 rules sit
/// in; `reports_late` / `report_decode_us` are tested on their own): the report counts every
/// decoded frame, none late (timecodes on the wall clock), with a decode time in microseconds.
#[cfg(feature = "jxs")]
#[test]
fn the_receivers_report_counts_the_decoded_frames_and_their_decode_time() {
    use crate::jxs_recv::{JxsReceiver, ReceiverConfig};
    use std::time::{Duration, Instant};
    let mut rx = JxsReceiver::bind(ReceiverConfig {
        send_reports: false,
        ..ReceiverConfig::new("127.0.0.1:0".parse().unwrap())
    })
    .unwrap();
    let port = rx.local_addr().unwrap().port();
    let (mut h, ready_rx) = JxsHandoff::unstarted();
    let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
    let opts = SenderOptions::new(BppMode::Fixed(4), None);
    assert!(h.start_threads(ready_rx, socket, 5, vec![0, 1], opts));
    let (w, ht) = (256u32, 64u32);
    let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i * 7 % 251) as u8).collect();
    let start = Instant::now();
    let mut next_frame = start;
    // well under the report period: the receiver's own report is never taken in between
    while start.elapsed() < Duration::from_millis(700) {
        if Instant::now() >= next_frame {
            h.offer(&JxsFrame {
                data: &frame,
                width: w,
                height: ht,
                stride: w * 2,
                yuyv: true,
                timecode_100ns: crate::jxs_recv::realtime_100ns(),
                capture_realtime_100ns: 0,
                emit_fps: 30,
                signal: None,
            });
            next_frame += Duration::from_millis(33);
        }
        rx.poll(Duration::from_millis(5)).unwrap();
    }
    let r = rx.take_report();
    assert!(r.frames >= 5, "{r:?}");
    let t = rx.totals();
    assert_eq!((t.decoder_opens, t.header_changes), (1, 0), "{t:?}");
    assert_eq!(r.late_frames, 0, "{r:?}");
    assert_eq!(r.lost_slices, 0, "{r:?}");
    assert_ne!(
        r.decode_p99_us,
        jxs_link::NO_DECODE_TIME,
        "the steady frames: {r:?}"
    );
    assert!(
        (10..100_000).contains(&r.decode_p99_us),
        "a real decode time in microseconds: {r:?}"
    );
}
