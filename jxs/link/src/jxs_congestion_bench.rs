//! Issue 1387 item 2 -- the bottleneck bench of the JPEG XS link's congestion control (test only).
//!
//! The owner's scenario (29.10.2026): someone starts a big download on the stream PC, its receive
//! link saturates, and the JPEG XS program link from strih must keep its picture, degrade
//! gracefully and climb back afterwards.
//!
//! The bench runs the REAL decision code on both ends -- the receiver's `CongestionMeter` +
//! `ReportWindow`, the sender's `PaceControl` (link pace + `PathDelay` + `Congestion`) and
//! `AutoBpp` -- over a modelled path:
//! - **Two clocks.** The receiver's clock runs 3 s ahead of the sender's and 20 ppm fast; the
//!   genlock timecode is the sender's. A receiver wall STEP is removed by the meter's `WallSteps`
//!   (review round 2: the arrival is read on the wall, the step correction when the frame is
//!   processed), so only the frame whose datagrams arrive across the step keeps it, uncorrected: a
//!   frame of residue, never a moved base.
//! - **The sender** encodes a 1080p frame every 1/30 s at the auto bpp; its packets come out of the
//!   encoder over the encode span (FEC parity included), `send()` returns at once at line rate or
//!   at the pace, and its own NIC serializes them at its link speed. A paced frame's sends can run
//!   late by the packet thread's own lateness (vstack#121), and a frame waits for the one before
//!   it: that wait is the sender's own queue (`PaceControl::on_frame_taken`).
//! - **The path** ends in the receiver's switch port: a drop-tail FIFO served at the port rate,
//!   shared with CROSS traffic. Packets are modelled in groups of 8 datagrams.
//!
//! Scenarios: (1) strih's 10 GbE sender into stream's 1 GbE port (1 MB buffer) with a download that
//! ramps 0 -> 600 Mb/s at 60..65 s, holds to 120 s and stops (unresponsive: harsher than TCP),
//! with and without the delay signal; (2) a 1 GbE cambox at line rate into the 10 GbE strih with
//! the capture-phase sawtooth of its timecodes and +-5 ms wall steps on the receiver (review round
//! 1): it must never read congestion.

use crate::jxs_auto_bpp::{AutoBpp, AutoBppConfig, Decision, Second, StepReason};
use crate::jxs_link::congestion_meter::CongestionMeter;
use crate::jxs_link::pace_auto::PaceSource;
use crate::jxs_link::{ReportWindow, SEGMENT_DATA_LEN};
use crate::jxs_send::PaceControl;

/// One modelled send: this many datagrams back to back.
const GROUP: usize = 8;
/// A full datagram on the wire (payload + headers + Ethernet), bytes.
const DGRAM_WIRE: f64 = 1538.0;
const FRAME_US: f64 = 1_000_000.0 / 30.0;
const RX_OFFSET_US: f64 = 3_000_000.0;
const RX_PPM: f64 = 20e-6;
const TC0_100NS: u64 = 17_617_300_000_000_000;

#[derive(Clone, Copy)]
struct Scenario {
    sender_link_mbps: f64,
    port_mbps: f64,
    port_buffer_bytes: f64,
    /// The receiver's link as its report names it.
    rx_link_mbps: u32,
    /// The cross traffic at the port (Mb/s) at a time (s).
    cross: fn(f64) -> f64,
    /// The encoder's span over a frame's packets (us).
    encode_us: f64,
    /// The cambox capture phase in its 60 fps slot drifts 1.2 ms a second (the timecode is the slot).
    phase_sawtooth: bool,
    /// Receiver wall steps: (at s, by us).
    rx_steps: &'static [(f64, f64)],
    /// SENDER wall steps (the fleet date step): (at s, by us). The genlock timecode follows the
    /// stepped wall; the sender's own first-send delay is read on its wall minus its own steps, so
    /// per frame the step cancels -- but the two ends' frame sets differ around it (review round 3).
    tx_steps: &'static [(f64, f64)],
    /// A burst of other traffic every frame at the receiver's port: (bytes, us after the frame's
    /// timecode). The strih program's NDI frame leaves strih's 10 GbE NIC as one burst and shares
    /// stream-snv's 1 GbE port with the JPEG XS frame (live 30.10.2026).
    cross_burst: Option<(f64, f64)>,
    /// From this time on (s) the burst carries these bytes (the program goes from black to
    /// cameras and its NDI frame grows).
    cross_burst_grows: Option<(f64, f64)>,
    /// The burst's offset moves each second to another point within +- this many us of its `at`
    /// (live 31.10.2026: the NDI program frame lands at a different point of the JPEG XS frame
    /// from one second to the next, so the stretch varies report to report).
    cross_burst_wander_us: f64,
    delay_signal: bool,
    end_s: f64,
    /// An explicit pace setting (0 = automatic): replays a pace the automatic one no longer picks.
    pace_setting_mbps: u32,
    /// How much longer a paced frame's sends take than its bytes at the pace (us): the packet
    /// thread's own lateness, spread over its sends (vstack#121: ~3 ms on strih-snv).
    send_lateness_us: f64,
    /// Every Nth frame runs this late instead (N, us): a right-skewed lateness (vstack#121 review
    /// round 3: its p50 is the plain lateness, its mean is not).
    send_lateness_spike: Option<(u64, f64)>,
}

fn download(t_s: f64) -> f64 {
    match t_s {
        t if t < 60.0 => 0.0,
        t if t < 65.0 => 600.0 * (t - 60.0) / 5.0,
        t if t < 120.0 => 600.0,
        _ => 0.0,
    }
}

fn quiet(_: f64) -> f64 {
    0.0
}

/// The drop-tail port: a fluid backlog in bytes.
struct Port {
    backlog: f64,
    at_us: f64,
    bytes_per_us: f64,
    buffer: f64,
}

impl Port {
    /// A send of `bytes` arriving at `t`; `None` = dropped, else the time its last byte left.
    fn push(&mut self, t: f64, bytes: f64) -> Option<f64> {
        if t > self.at_us {
            self.backlog = (self.backlog - (t - self.at_us) * self.bytes_per_us).max(0.0);
            self.at_us = t;
        }
        if self.backlog + bytes > self.buffer {
            return None;
        }
        self.backlog += bytes;
        Some(self.at_us + self.backlog / self.bytes_per_us)
    }
}

#[derive(Debug, Default)]
struct Outcome {
    bpp_at_60s: u32,
    first_congestion_step_s: Option<f64>,
    congestion_steps: u32,
    /// Pace changes after the first 30 s that the congestion factor made (a settled link has none:
    /// no sawtooth). A frame-spread pace also follows each bpp step (vstack #18): those are no
    /// sawtooth and are not counted.
    congestion_pace_changes_after_30s: u32,
    /// Pace changes after 200 s (long after the download: the recovered link must settle).
    pace_changes_after_200s: u32,
    /// Pace changes after 300 s.
    pace_changes_after_300s: u32,
    first_jxs_drop_s: Option<f64>,
    /// Frames with any lost datagram while the download ran (60..120 s) and after 70 s.
    lossy_frames_download: u32,
    lossy_frames_after_70s: u32,
    /// The time of the last frame with a lost datagram (s).
    last_lossy_s: Option<f64>,
    /// The seconds after 120 s with a lossy frame (camera-box#1534: a weak receiver NIC).
    lossy_seconds_after_120s: Vec<u32>,
    lossy_frames: u32,
    /// The largest share of one frame's datagrams lost.
    worst_frame_loss: f64,
    min_bpp_download: u32,
    bpp_at_end: u32,
    pace_at_end: (u32, Option<PaceSource>),
    cross_dropped_bytes: f64,
    /// Pace changes of any source between 55 and 130 s (around the download).
    pace_changes_55_130s: u32,
    /// The longest a frame waited in the sender's own queue (us).
    max_queue_wait_us: f64,
    /// Frames that waited so long that every picture of the program link's pool was taken behind
    /// them (`MAX_FRAMES_IN_FLIGHT` - 1 intervals): live, the next one would drop busy.
    frames_past_the_pool: u32,
}

/// The other traffic at the receiver's port during the frame starting at `t0` (us): the
/// per-frame burst, then the continuous cross traffic (its next packet carried across frames in
/// `next_cross_us`). Each event is one group of datagrams, `false` = not ours.
fn cross_events(sc: &Scenario, t0: f64, next_cross_us: &mut f64, events: &mut Vec<(f64, bool)>) {
    let t_s = t0 / 1e6;
    let span_end = t0 + FRAME_US;
    if let Some((bytes, at)) = sc.cross_burst.map(|(b, at)| match sc.cross_burst_grows {
        Some((from_s, grown)) if t_s >= from_s => (grown, at),
        _ => (b, at),
    }) {
        let at = at + sc.cross_burst_wander_us * wander_unit(t_s.floor() as u64);
        for g in 0..(bytes / (GROUP as f64 * DGRAM_WIRE)).ceil() as usize {
            // the burst leaves strih's 10 GbE NIC at line rate
            events.push((
                t0 + at + g as f64 * GROUP as f64 * DGRAM_WIRE * 8.0 / 10_000.0,
                false,
            ));
        }
    }
    while *next_cross_us < span_end {
        let c = (sc.cross)(*next_cross_us / 1e6);
        if c < 1.0 {
            // (under 1 Mb/s the next packet would land seconds away: none this frame)
            *next_cross_us = span_end;
            break;
        }
        events.push((*next_cross_us, false));
        *next_cross_us += (GROUP as f64 * DGRAM_WIRE * 8.0) / c;
    }
}

/// A fixed pseudo-random value in -1..=1 per second (splitmix64), so a run is reproducible.
fn wander_unit(second: u64) -> f64 {
    let mut z = second.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    (z >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
}

fn run(sc: Scenario) -> Outcome {
    let mut out = Outcome {
        min_bpp_download: u32::MAX,
        ..Outcome::default()
    };
    let mut auto = AutoBpp::new(AutoBppConfig::new(4, 8));
    let mut pace = PaceControl::new(sc.pace_setting_mbps, None);
    pace.set_own_link(Some(sc.sender_link_mbps as u32));
    let mut bpp = 4u32;
    auto.applied(bpp, TC0_100NS);
    let mut pace_mbps = 0u32;
    let mut port = Port {
        backlog: 0.0,
        at_us: 0.0,
        bytes_per_us: sc.port_mbps / 8.0,
        buffer: sc.port_buffer_bytes,
    };
    let mut meter = CongestionMeter::default();
    let mut window = ReportWindow::default();
    let mut next_cross_us = 0.0f64;
    let mut pace_free_us = 0.0f64;
    let mut nic_free_us = 0.0f64;
    let frames = (sc.end_s * 30.0) as u64;
    for k in 0..frames {
        let t0 = k as f64 * FRAME_US;
        let t_s = t0 / 1e6;
        let tx_step: f64 = sc
            .tx_steps
            .iter()
            .filter(|(at, _)| t_s >= *at)
            .map(|(_, by)| by)
            .sum();
        let tc = (TC0_100NS as i64 + ((t0 + tx_step) * 10.0) as i64) as u64;
        if auto.target() != bpp {
            bpp = auto.target();
            auto.applied(bpp, tc);
        }
        // the frame is submitted at its slot; the packet thread takes it once the previous frame's
        // paced sends are done
        let submitted = t0
            + if sc.phase_sawtooth {
                (t_s * 1_200.0) % 16_667.0
            } else {
                0.0
            };
        let wait = if pace_mbps > 0 {
            (pace_free_us - submitted).max(0.0)
        } else {
            0.0
        };
        out.max_queue_wait_us = out.max_queue_wait_us.max(wait);
        if wait >= (crate::jxs_send::MAX_FRAMES_IN_FLIGHT - 1) as f64 * FRAME_US {
            out.frames_past_the_pool += 1;
        }
        pace.on_frames(1920, 1080, bpp);
        if let Some(d) = pace.on_frame_taken(tc, (wait * 10.0) as i64) {
            pace_mbps = d.mbps;
            if (55.0..130.0).contains(&t_s) {
                out.pace_changes_55_130s += 1;
            }
            if t_s >= 30.0 && d.source == PaceSource::Congestion {
                out.congestion_pace_changes_after_30s += 1;
            }
            if t_s >= 200.0 {
                out.pace_changes_after_200s += 1;
            }
            if t_s >= 300.0 {
                out.pace_changes_after_300s += 1;
            }
        }
        let code = 1920.0 * 1080.0 * bpp as f64 / 8.0;
        // the data datagrams plus one FEC parity per 12 (per slice: ~1 in 11)
        let dgrams = (code / SEGMENT_DATA_LEN as f64).ceil() as usize;
        let dgrams = dgrams + dgrams.div_ceil(11);
        let groups = dgrams.div_ceil(GROUP);
        let lateness_us = match sc.send_lateness_spike {
            Some((n, l)) if k % n == n - 1 => l,
            _ => sc.send_lateness_us,
        };
        let phase = if sc.phase_sawtooth {
            (t_s * 1_200.0) % 16_667.0
        } else {
            0.0
        };
        // our sends, then the cross traffic of the same span, through the port in time order
        let mut events: Vec<(f64, bool)> = Vec::with_capacity(groups + 64);
        let (mut first_send, mut last_send) = (None::<f64>, 0.0f64);
        for g in 0..groups {
            let produced = t0 + phase + 2_000.0 + g as f64 * sc.encode_us / groups as f64;
            let sent_at = if pace_mbps > 0 {
                let at = produced.max(pace_free_us);
                pace_free_us = at
                    + (GROUP as f64 * DGRAM_WIRE * 8.0) / pace_mbps as f64
                    + lateness_us / groups as f64;
                at
            } else {
                produced
            };
            let nic = sent_at.max(nic_free_us);
            nic_free_us = nic + (GROUP as f64 * DGRAM_WIRE * 8.0) / sc.sender_link_mbps;
            first_send.get_or_insert(sent_at);
            last_send = sent_at;
            events.push((nic_free_us, true));
        }
        cross_events(&sc, t0, &mut next_cross_us, &mut events);
        events.sort_by(|a, b| a.0.total_cmp(&b.0));
        // `WallSteps` removes a step from every frame processed after it; the frame that arrived
        // across it (its first datagram before, its processing after) keeps it once
        let rx_step: f64 = sc
            .rx_steps
            .iter()
            .filter(|(at, _)| t_s >= *at && t_s < *at + FRAME_US / 1e6)
            .map(|(_, by)| by)
            .sum();
        let (mut first_rx, mut last_rx, mut got) = (None::<f64>, 0.0f64, 0usize);
        for (at, ours) in events {
            match port.push(at, GROUP as f64 * DGRAM_WIRE) {
                Some(left) if ours => {
                    let rx = (left + 50.0) * (1.0 + RX_PPM) + RX_OFFSET_US + rx_step;
                    first_rx.get_or_insert(rx);
                    last_rx = rx;
                    got += GROUP;
                }
                Some(_) => {}
                None if ours => {
                    out.first_jxs_drop_s.get_or_insert(at / 1e6);
                }
                None => out.cross_dropped_bytes += GROUP as f64 * DGRAM_WIRE,
            }
        }
        let first_send = first_send.unwrap_or(last_send);
        // the bytes that left on the pace up to the last send (the span carries them)
        pace.on_wire(
            (last_send - first_send) / 1000.0,
            (groups.saturating_sub(1) * GROUP) as u64 * DGRAM_WIRE as u64,
        );
        // the sender's wall minus its own steps: the step is in the timecode only, and the
        // sender's `WallSteps` reads it
        pace.on_first_send(
            tc,
            (first_send * 10.0) as i64 + TC0_100NS as i64,
            (tx_step * 10.0) as i64,
        );
        let sent = groups * GROUP;
        let lost = sent.saturating_sub(got);
        let to_100ns = |us: f64| (us * 10.0) as i64 + TC0_100NS as i64;
        meter.note_frame(
            tc,
            first_rx.map(to_100ns).unwrap_or(0),
            to_100ns(last_rx),
            lost as u32,
        );
        window.note_frame(lost as u32, tc, false, first_rx.map(|_| 500));
        if (60.0..120.0).contains(&t_s) {
            out.min_bpp_download = out.min_bpp_download.min(bpp);
            if lost > 0 {
                out.lossy_frames_download += 1;
            }
        }
        if lost > 0 {
            out.lossy_frames += 1;
            out.last_lossy_s = Some(t_s);
            if t_s >= 70.0 {
                out.lossy_frames_after_70s += 1;
            }
            if t_s >= 120.0 {
                let sec = t_s as u32;
                if out.lossy_seconds_after_120s.last() != Some(&sec) {
                    out.lossy_seconds_after_120s.push(sec);
                }
            }
        }
        out.worst_frame_loss = out.worst_frame_loss.max(lost as f64 / sent as f64);
        if k == 60 * 30 {
            out.bpp_at_60s = bpp;
        }
        // once a second: the receiver's report, then the sender's second
        if k % 30 == 29 {
            let now_s = (t0 + FRAME_US) / 1e6;
            let mut r = window.take(100, 0);
            r.link_mbps = sc.rx_link_mbps;
            let c = meter.take();
            if sc.delay_signal {
                r.delay_mean_us = c.delay_mean_us;
                r.delay_spread_us = c.delay_spread_us;
                r.span_p50_us = c.span_p50_us;
            }
            pace.on_report(&r, now_s);
            auto.note_report(r, now_s);
            let second = Second {
                frames: 30,
                encode_load: 0.3,
                dropped_busy: 0,
                encode_errors: 0,
                congested: pace.take_bpp_down(),
            };
            if let Decision::Step { to, reason, .. } = auto.tick(&second, now_s) {
                if reason == StepReason::Congestion && to < bpp {
                    out.congestion_steps += 1;
                    out.first_congestion_step_s.get_or_insert(now_s);
                }
            }
        }
    }
    out.bpp_at_end = bpp;
    let d = pace.decision();
    out.pace_at_end = (d.mbps, Some(d.source));
    out
}

const STRIH_TO_STREAM: Scenario = Scenario {
    sender_link_mbps: 10_000.0,
    port_mbps: 1_000.0,
    port_buffer_bytes: 1_000_000.0,
    rx_link_mbps: 1000,
    cross: download,
    encode_us: 10_000.0,
    phase_sawtooth: false,
    rx_steps: &[],
    tx_steps: &[],
    cross_burst: None,
    cross_burst_grows: None,
    cross_burst_wander_us: 0.0,
    delay_signal: true,
    end_s: 420.0,
    pace_setting_mbps: 0,
    send_lateness_us: 0.0,
    send_lateness_spike: None,
};

#[test]
fn the_link_survives_a_saturating_download_and_climbs_back() {
    let o = run(STRIH_TO_STREAM);
    eprintln!("{o:?}");
    assert_eq!(o.bpp_at_60s, 8, "the quiet link climbs to 8 bpp first");
    assert!(
        o.cross_dropped_bytes > 0.0,
        "the download really saturates the port"
    );
    // vstack #23 (owner 19.11.2026: no other traffic on the production boxes, zero loss is for
    // the program itself): a download is a resilience case, not production. With each frame
    // spread over 80 % of its interval the queue drains later, so the adaptation costs more lossy
    // frames than the old half-interval pace (66 against 1), but it still adapts within half a
    // minute of the onset and holds clean for the rest of the download.
    assert!(
        o.first_congestion_step_s.is_some(),
        "the queue growth stepped the bpp down"
    );
    assert!(
        o.worst_frame_loss < 0.25,
        "no frame loses its picture: worst {:.3}",
        o.worst_frame_loss
    );
    assert!(
        o.last_lossy_s.is_none_or(|t| t < 95.0),
        "adapted within 30 s of the onset, clean to the end: last loss {:?}",
        o.last_lossy_s
    );
    assert!(
        o.lossy_frames_download <= 90,
        "a bounded adaptation (66 at vstack #23): {}",
        o.lossy_frames_download
    );
    assert!(o.min_bpp_download < 8, "it degraded the bpp, gracefully");
    assert_eq!(o.bpp_at_end, 8, "back to 8 bpp after the download");
    assert_eq!(
        o.pace_at_end,
        (721, Some(PaceSource::FrameSpread)),
        "back to the full frame spread"
    );
}

/// The control the bench measures against: the same path with the delay signal withheld (a
/// version-1 receiver) leaves only the loss reports, and the link loses datagrams first.
#[test]
fn without_the_delay_signal_the_same_download_costs_lost_datagrams_first() {
    let o = run(Scenario {
        delay_signal: false,
        end_s: 130.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    assert!(o.first_congestion_step_s.is_none());
    assert!(o.first_jxs_drop_s.is_some(), "loss is the only signal left");
    assert!(
        o.lossy_frames_download >= 50,
        "loss-driven alone loses far more: {}",
        o.lossy_frames_download
    );
}

/// Review round 1: a 1 GbE cambox at line rate into the 10 GbE strih. Its NIC needs ~19 ms of
/// wire for an 8 bpp frame its encoder hands over in ~14 ms, its timecodes carry the capture
/// phase sawtooth, and the receiver's wall clock steps +5 ms then -5 ms: none of it is congestion.
#[test]
fn a_line_rate_cambox_with_a_phase_sawtooth_and_clock_steps_never_reads_congestion() {
    let o = run(Scenario {
        sender_link_mbps: 1_000.0,
        port_mbps: 10_000.0,
        port_buffer_bytes: 4_000_000.0,
        rx_link_mbps: 10_000,
        cross: quiet,
        encode_us: 13_800.0,
        phase_sawtooth: true,
        rx_steps: &[(70.0, 5_000.0), (90.0, -5_000.0)],
        tx_steps: &[],
        cross_burst: None,
        cross_burst_grows: None,
        cross_burst_wander_us: 0.0,
        delay_signal: true,
        end_s: 120.0,
        pace_setting_mbps: 0,
        send_lateness_us: 0.0,
        send_lateness_spike: None,
    });
    eprintln!("{o:?}");
    assert_eq!(o.congestion_steps, 0, "never a congestion step");
    assert_eq!(o.lossy_frames, 0);
    assert_eq!(o.bpp_at_60s, 8);
    assert_eq!(o.bpp_at_end, 8, "it stays at 8 bpp");
    assert_eq!(
        o.pace_at_end,
        (0, Some(PaceSource::LineRate)),
        "a cambox is never paced"
    );
}

/// Review round 3: the nightly fleet DATE step on the SENDER (+200 ms, later -200 ms) on a quiet
/// paced path. Per frame the step cancels (timecode and own delay move together), but the
/// receiver's frames of one period and the sender's timecode window around the newest one are not
/// the same frames across the step: a mean over each must never read as a queue.
#[test]
fn a_sender_date_step_never_reads_as_a_queue() {
    let o = run(Scenario {
        cross: quiet,
        tx_steps: &[(70.5, 200_000.0), (85.3, 30_000.0), (100.4, -200_000.0)],
        end_s: 130.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    assert_eq!(o.congestion_steps, 0, "never a congestion step");
    assert_eq!(o.lossy_frames, 0);
    assert_eq!(o.bpp_at_end, 8);
    assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)));
}

/// Live 30.10.2026 (strih-snv -> stream-snv, the coordinator's run of the merged branch): the
/// encoder hands a frame over ~13.4 ms, and the program's NDI frame (~400 KB) reaches stream-snv's
/// 1 GbE port as one burst near the end of each JPEG XS frame. The arrival span reads ~2-3 ms
/// longer than the send span every report while the first datagram's queue stays ~0 and nothing
/// is lost. It read "path overuse" every ~8 s, so the pace sawed 900 -> 738 and the auto bpp was
/// asked down at each one: it stayed at 4 (the fixed-pace build had reached 8 in ~40 s). It must
/// climb to 8, keep the receiver-link pace without a sawtooth, and never take a congestion step.
#[test]
fn the_programs_ndi_burst_sharing_the_port_is_not_congestion() {
    let o = run(Scenario {
        cross: quiet,
        encode_us: 11_800.0,
        cross_burst: Some((250_000.0, 13_000.0)),
        end_s: 180.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    assert_eq!(o.congestion_steps, 0, "never a congestion step");
    assert_eq!(o.lossy_frames, 0);
    assert_eq!(o.bpp_at_60s, 8, "8 bpp within the first minute");
    assert_eq!(o.bpp_at_end, 8);
    assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)));
    // vstack #18: the frame-spread pace follows the bpp's climb, then no change: no sawtooth
    assert_eq!(o.congestion_pace_changes_after_30s, 0, "no pace sawtooth");
}

/// The same NDI burst plus the owner's saturating download: the link still backs off before the
/// buffer overflows and climbs back afterwards (the burst must not blind the real signal). The
/// trade-off, stated: at 8 bpp the burst holds a quarter of the 1 MB port buffer each frame, and
/// the ~6 s around the download's onset cost ~55 lossy frames. The OLD raw rule lost none here --
/// because its false overuse had held the link at 4 bpp, with a permanent pace sawtooth, all the
/// time before. The version-1 receiver on the same path (no delay signal) is pinned below.
#[test]
fn with_the_ndi_burst_a_saturating_download_still_backs_off_and_recovers() {
    let o = run(Scenario {
        cross_burst: Some((250_000.0, 13_000.0)),
        encode_us: 11_800.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    // vstack #23: a resilience case outside production (see the plain download bench)
    let first_step = o.first_congestion_step_s.expect("a congestion step");
    assert!(
        (60.0..66.0).contains(&first_step),
        "first step {first_step}"
    );
    assert!(
        o.lossy_frames_download <= 170,
        "a bounded adaptation (135 at vstack #23): {}",
        o.lossy_frames_download
    );
    assert!(
        o.last_lossy_s.is_none_or(|t| t < 95.0),
        "adapted within 30 s of the onset, clean to the end: last loss {:?}",
        o.last_lossy_s
    );
    assert_eq!(o.bpp_at_end, 8, "back to 8 bpp");
    assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)));
    assert_eq!(
        o.pace_changes_after_200s, 0,
        "the recovered link settles: no sawtooth from a base learnt under the cut pace"
    );
}

/// The version-1 receiver (no delay signal) on the download + NDI burst path: the comparison the
/// bound above relies on, measured.
#[test]
fn without_the_delay_signal_the_ndi_burst_download_loses_far_more() {
    let o = run(Scenario {
        cross_burst: Some((250_000.0, 13_000.0)),
        encode_us: 11_800.0,
        delay_signal: false,
        end_s: 130.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    assert!(
        o.lossy_frames_download >= 100,
        "{}",
        o.lossy_frames_download
    );
    assert!(o.lossy_frames_after_70s > 0, "still losing after 70 s");
}

/// Review of the live fix: the program goes from black (a 50 KB NDI frame) to cameras (250 KB) at
/// 90 s, long after the link settled at 8 bpp. The offset steps up and stays: at most one step,
/// back at 8 bpp and the frame spread well before the end, and no pace change in the last 100 s.
#[test]
fn the_ndi_burst_growing_later_never_saws_the_link() {
    let o = run(Scenario {
        cross: quiet,
        encode_us: 11_800.0,
        cross_burst: Some((50_000.0, 13_000.0)),
        cross_burst_grows: Some((90.0, 250_000.0)),
        end_s: 300.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    assert!(o.congestion_steps <= 1, "{}", o.congestion_steps);
    assert_eq!(o.lossy_frames, 0);
    assert_eq!(o.bpp_at_end, 8);
    assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)));
    assert_eq!(o.pace_changes_after_200s, 0, "settled");
}

/// The program's NDI frame growing from 50 KB to 1 MB at 90 s (review of the live fix: at the old
/// half-interval pace a 600 KB growth crossed the stretch bound and the base had to re-learn).
/// With each frame spread over 80 % of its interval (vstack #23) the grown burst (~8 ms of the 1
/// GbE port, more than the 6.7 ms gap) is absorbed by the port buffer and the ~28 % of the port
/// the paced frame leaves free while it is sent: no queue that reads as overuse, nothing lost,
/// 8 bpp and the frame spread throughout. (The re-learn of an aged base is covered by `jxs_congestion`'s own
/// tests; a burst past the port's capacity, ~1.2 MB here, overflows it and reads as loss.)
#[test]
fn the_ndi_burst_growing_within_the_spread_s_gap_is_not_congestion() {
    let o = run(Scenario {
        cross: quiet,
        encode_us: 11_800.0,
        cross_burst: Some((50_000.0, 13_000.0)),
        cross_burst_grows: Some((90.0, 1_000_000.0)),
        end_s: 400.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    assert_eq!(o.congestion_steps, 0, "{}", o.congestion_steps);
    assert_eq!(o.lossy_frames, 0);
    assert_eq!(o.bpp_at_end, 8);
    assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)));
    assert_eq!(o.pace_changes_after_300s, 0, "settled");
}

/// Live 31.10.2026 09:21-09:30 (strih-snv -> stream-snv, bundle 7d763ad2ab, the first end-to-end
/// JPEG XS run): the NDI program frame lands at a DIFFERENT point of the JPEG XS frame from one
/// second to the next, so the stretch varies report to report (the overuse lines read
/// `span_rx/tx_ms` 14.3/12.0, 13.9/12.4, 15.2/12.8 with queue_ms 0.2-0.3, nothing lost). Judged
/// against the MINIMUM of 30 s, an ordinary report crossed the bound: 39 overuses in ~7 min, the
/// pace sawed 900 -> 720 and the program link never left 4 bpp. A varying stretch with no queue is
/// not congestion: 8 bpp, the frame-spread pace, no congestion step, no sawtooth.
#[test]
fn an_ndi_burst_landing_at_a_varying_point_is_not_congestion() {
    let o = run(Scenario {
        cross: quiet,
        encode_us: 11_800.0,
        cross_burst: Some((400_000.0, 14_000.0)),
        cross_burst_wander_us: 6_000.0,
        end_s: 180.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    assert_eq!(o.congestion_steps, 0, "never a congestion step");
    assert_eq!(o.lossy_frames, 0);
    assert_eq!(o.bpp_at_60s, 8, "8 bpp within the first minute");
    assert_eq!(o.bpp_at_end, 8);
    assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)));
    // vstack #18: the frame-spread pace follows the bpp's climb, then no change: no sawtooth
    assert_eq!(o.congestion_pace_changes_after_30s, 0, "no pace sawtooth");
}

/// The same varying burst plus the owner's saturating download: the link must still back off and
/// recover (a base that tolerates the varying burst must not blind the real signal).
#[test]
fn with_a_varying_ndi_burst_a_saturating_download_still_backs_off_and_recovers() {
    let o = run(Scenario {
        encode_us: 11_800.0,
        cross_burst: Some((400_000.0, 14_000.0)),
        cross_burst_wander_us: 6_000.0,
        ..STRIH_TO_STREAM
    });
    eprintln!("{o:?}");
    let first = o.first_congestion_step_s.expect("the download is seen");
    assert!((60.0..66.0).contains(&first), "first step at {first}");
    assert!(o.min_bpp_download < 8, "it steps down during the download");
    // vstack #23: a resilience case outside production (see the plain download bench)
    assert!(
        o.lossy_frames_download <= 130,
        "a bounded adaptation (100 at vstack #23): {}",
        o.lossy_frames_download
    );
    assert!(
        o.last_lossy_s.is_none_or(|t| t < 95.0),
        "adapted within 30 s of the onset, clean to the end: last loss {:?}",
        o.last_lossy_s
    );
    assert_eq!(o.bpp_at_end, 8);
    assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)));
}

/// camera-box#1534 (live 18.11.2026 on stream-snv): strih's 10 GbE output into a stream box whose
/// USB 2.5 GbE NIC (RTL8156B, r8152) reports 2500 Mb/s but drains frame bursts slower than that
/// (modelled as 2000 Mb/s with a 150 KB ring). The encoder's slices leave in bursts faster than any
/// pace here, so the pace sets the burst rate on the wire.
const USB_NIC_STREAM: Scenario = Scenario {
    sender_link_mbps: 10_000.0,
    port_mbps: 2_000.0,
    port_buffer_bytes: 150_000.0,
    rx_link_mbps: 2500,
    cross: quiet,
    encode_us: 4_000.0,
    end_s: 650.0,
    ..STRIH_TO_STREAM
};

/// The pace the program output used to run on that path, 90 % of the 2.5 GbE link (2250 Mb/s),
/// replayed as a fixed setting: it overflows the NIC again and again (the bench reproduces the
/// live fault). A fixed setting is exempt from the congestion factor, which could lower the old
/// receiver-link pace for a while (live it climbed straight back): this is its worst case.
#[test]
fn the_old_ninety_percent_of_the_link_pace_overflows_a_usb_receiver_nic() {
    let o = run(Scenario {
        pace_setting_mbps: 2250,
        ..USB_NIC_STREAM
    });
    eprintln!("{o:?}");
    assert!(
        o.lossy_seconds_after_120s.len() >= 2,
        "repeated overflows: {:?}",
        o.lossy_seconds_after_120s
    );
}

/// vstack #18 (owner 18.11.2026: the stream box has no low-latency requirement): the program
/// output spreads each frame over 80 % of its interval (721 Mb/s at 8 bpp, vstack #23), far under what the USB
/// NIC drains: no loss, no congestion step, 8 bpp, the pace never needs a hand-set number.
#[test]
fn the_frame_spread_program_output_never_overflows_a_usb_receiver_nic() {
    let o = run(Scenario {
        end_s: 3_600.0,
        ..USB_NIC_STREAM
    });
    eprintln!("{o:?}");
    assert_eq!(o.lossy_frames, 0, "not one lossy frame in an hour");
    assert_eq!(o.congestion_steps, 0);
    assert_eq!(o.bpp_at_end, 8);
    assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)));
    assert_eq!(o.congestion_pace_changes_after_30s, 0, "no pace sawtooth");
}

/// vstack#121 review round 2: the strih sender's packet thread runs late (strih-snv: ~3 ms a
/// frame, the live case; 4.5 ms, the review's) on the saturating download. A cut to the plain
/// frame's need (1.1x) left such a sender no slack: base fell 1.8 s behind its own frames (1610
/// past the pool: dropped busy live), and lifting the cut over the backlog sawed the pace 79 times
/// between 55 and 130 s. The cut's floor counts the sender's lateness, so its queue stays empty, the
/// pace changes no more than on a sender with no lateness, and the download is adapted to as
/// before (the bpp steps; `the_link_survives_a_saturating_download_and_climbs_back`). Review round
/// 3: a right-skewed lateness (1.5 ms on four frames, 17 or 20 ms on the fifth) costs the packet
/// thread its MEAN, not its p50: a floor on the p50 sawed the 17 ms case's pace 66 times, and its
/// frames waited 38.5 ms behind their own sender. At 20 ms the auto bpp settles at 4 bpp, and its
/// one climb back to 5 bpp at 111 s loses for a second (the port at ~96 %, and a spike's ~15 ms
/// wait leaves the next frames no gap): that case keeps its queue and its pace, and its loss is
/// bounded at its own measure (99 lossy frames, the last at 111.9 s: at most 110, before 115 s),
/// not the plain download's. The p50 floor lost to 113.9 s there too; base lost less, but ran
/// 2.7 s behind its own frames (2154 past the pool). A sender whose mean lateness puts the floor at
/// the frame spread gets no pace cut at all, whatever its frame's size: over 3636 us (1e6 / 33 -
/// 1e6 / 37.5) the frame at 1/1.1 of the interval with it takes more than 80 %, and the Mb/s
/// rounding moves that by some tens of us (at 8 bpp the floor reaches the 721 spread at 3620 us
/// and is over it from 3657 us; 745 at 4.5 ms). The bench's frame is 3-5 % under the pace's
/// estimate at 5-6 bpp, so against the estimate its 4.5 ms read as ~2.9 ms and still cut. Review
/// round 5: a spike just over one interval that recurs (36 ms on every 8th frame, 40 ms on every
/// 10th, on 1.5 ms) still costs the packet thread its time, so the floor counts it: left out as a
/// stall, the cut landed where the sender could not keep up and its own backlog lifted it again
/// (184 and 150 congestion pace changes after 30 s, against 0). The frame after such a spike waits
/// its overrun (up to 35.3 ms behind 40 ms), never more than the spike - 4 ms, and the climb back at
/// ~112 s loses as at 20 ms.
#[test]
fn a_late_sender_on_a_download_keeps_its_queue_and_steadies_its_pace() {
    // (lateness, spike, most lossy frames, the last loss before)
    for (lateness_us, spike, lossy_max, last_lossy_before_s) in [
        (3_000.0, None, 90, 95.0),
        (4_500.0, None, 90, 95.0),
        (1_500.0, Some((5, 17_000.0)), 90, 95.0),
        (1_500.0, Some((5, 20_000.0)), 110, 115.0),
        (1_500.0, Some((8, 36_000.0)), 90, 115.0),
        (1_500.0, Some((10, 40_000.0)), 90, 115.0),
    ] {
        let o = run(Scenario {
            send_lateness_us: lateness_us,
            send_lateness_spike: spike,
            ..STRIH_TO_STREAM
        });
        let at = format!("{lateness_us} us, spike {spike:?}");
        eprintln!("{at}: {o:?}");
        let mean_us = spike.map_or(lateness_us, |(n, l): (u64, f64)| {
            (lateness_us * (n - 1) as f64 + l) / n as f64
        });
        assert_eq!(o.frames_past_the_pool, 0, "{at}: frames dropped busy");
        // no backlog: a frame waits at most one interval; behind a spike, at most that spike's own
        // overrun (the spike + the 2 ms produce offset + ~26.65 ms of wire at 8 bpp - one
        // interval = the spike - 4.69 ms, as measured), so a floor that cuts under the sender shows
        // here too
        let wait_bound_us = spike.map_or(FRAME_US, |(_, l): (u64, f64)| l - 4_000.0);
        assert!(
            o.max_queue_wait_us < wait_bound_us,
            "{at}: a frame waited {:.1} ms behind its own sender",
            o.max_queue_wait_us / 1000.0
        );
        assert!(
            o.congestion_pace_changes_after_30s <= 8,
            "{at}: a sawtooth: {} congestion pace changes",
            o.congestion_pace_changes_after_30s
        );
        if mean_us > 3_700.0 {
            assert_eq!(
                o.congestion_pace_changes_after_30s, 0,
                "{at}: the floor is over the frame spread: no pace cut at all"
            );
        }
        assert!(
            o.pace_changes_55_130s <= 12,
            "{at}: {} pace changes over the download",
            o.pace_changes_55_130s
        );
        assert!(o.first_congestion_step_s.is_some_and(|t| t < 66.0), "{at}");
        assert!(o.worst_frame_loss < 0.25, "{at}: {}", o.worst_frame_loss);
        assert!(
            o.last_lossy_s.is_none_or(|t| t < last_lossy_before_s),
            "{at}: {:?}",
            o.last_lossy_s
        );
        assert!(
            o.lossy_frames_download <= lossy_max,
            "{at}: {}",
            o.lossy_frames_download
        );
        assert_eq!(o.bpp_at_end, 8, "{at}");
        assert_eq!(o.pace_at_end, (721, Some(PaceSource::FrameSpread)), "{at}");
    }
}
