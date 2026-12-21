//! Issue 1387: the packet thread's automatic pace -- what it knows about both links, the
//! decision (`jxs_link::pace_auto::decide`, pure) and the one log line per change -- and the
//! delay-based congestion control of the path (`crate::jxs_congestion`), fed the receiver's
//! queuing delay + arrival span and this sender's own send spans: it lowers the pace factor and
//! asks the auto bpp for a step down, as early as the delay signal shows (with the program spread
//! over 80 % of its interval, vstack #23, a saturating cross traffic can still cost frames first).
//!
//! The receiver's link comes from its report (version 2, `link_mbps`); the sender's own link is
//! re-read from sysfs once a second ([`PaceControl::refresh_own_link`]), so a port renegotiated to
//! another speed, or a cable moved to another NIC, takes effect within a second with no setting.
//!
//! **The sender's own backlog is drained at the frame spread** (vstack#121, strih-snv 21.12.2026):
//! a frame whose first send left more than one frame interval after the sender's own quiet delay
//! (its host stalled, the frames behind it queued) puts the sender in backlog until a frame is back
//! under a quarter interval. Meanwhile the pace applies no congestion factor: the frame spread's
//! 20 % slack is what drains the backlog, and at the frame's need (1.1x) the packet thread's own
//! lateness (~3 ms a frame on strih-snv) left none, so one 130 ms stall held a full queue for
//! 15-30 s. A report over such a window holds the factor (`crate::jxs_congestion` module doc).

use crate::jxs_congestion::{Congestion, PathDelay, PathReport, PathState, StretchMode};
use crate::jxs_link::pace_auto::{self, PaceDecision, PaceInputs};
use crate::jxs_link::ReceiverReport;

/// Send spans kept for the path report (one second of frames at 30 fps).
const SEND_SPANS: usize = 30;
/// Own first-send delays kept (ten seconds of frames): a report's mean covers the second before
/// it, the own-backlog window [`OWN_BACKLOG_WINDOW_100NS`] two, and the quiet own delay is the
/// least over all of them.
const OWN_DELAYS: usize = 300;
/// A report's own-backlog window: its newest two seconds by timecode. The receiver's second holds
/// the frames FINISHED in it, up to ~37 while the sender catches up, so it reaches further back than
/// the sender's own second (vstack#121).
const OWN_BACKLOG_WINDOW_100NS: u64 = 20_000_000;
/// The sender's own wall steps (`WallSteps::steps_100ns`, read with each first send) moving by
/// more than this between two frames = its wall stepped under its timecode (the nightly fleet date
/// step, or a smaller dantesync step): a new step epoch. `CLOCK_REALTIME - CLOCK_MONOTONIC` also
/// moves by the slew (ppm) and by read jitter, both far below 1 ms between two frames. 100 ns.
const OWN_STEP_100NS: i64 = 10_000;

/// The sender's own delay over a report's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnMean {
    /// No own first send in the window.
    Unknown,
    /// The window spans an own wall step (or follows one): not judged.
    Unjudged,
    /// The mean (us).
    Judged(i64),
}

/// The pace the sending thread runs, and why.
#[derive(Debug, Clone)]
pub struct PaceControl {
    /// The explicit setting (0 = automatic).
    setting_mbps: u32,
    /// The interface the sender's socket sends on (`None` = unknown).
    own_iface: Option<String>,
    own_link_mbps: Option<u32>,
    receiver_link_mbps: Option<u32>,
    /// The geometry and bpp of the frames being sent (the safe start's frame spread).
    width: u32,
    height: u32,
    bpp: u32,
    fps: u32,
    /// The congestion controller's factor in percent (100 = none).
    congestion_pct: u32,
    current: Option<PaceDecision>,
    /// The delay-based congestion control and what it is fed.
    congestion: Congestion,
    send_spans_us: std::collections::VecDeque<u32>,
    /// The newest queuing delay (us): the receiver's delay minus this sender's own ([`PathDelay`]).
    queue_delay_us: Option<u32>,
    path_delay: PathDelay,
    /// Per frame: its timecode, this sender's own delay (first send - timecode, both 100 ns), the
    /// step epoch it was sent in and its own backlog (the delay above the epoch's least, 100 ns).
    own_delays: std::collections::VecDeque<(u64, i64, u64, i64)>,
    /// The sender is behind its own frames (module doc, vstack#121): no congestion factor.
    own_backlog: bool,
    /// Bumped at every own step ([`OWN_STEP_100NS`]).
    epoch: u64,
    /// The own wall steps read with the previous first send (100 ns).
    last_steps_100ns: Option<i64>,
    /// The seq of the last report handled (a duplicated datagram is handled once).
    last_report_seq: Option<u32>,
    /// The epoch of the previous report's own window (`None` = it was not one epoch).
    last_report_epoch: Option<u64>,
    /// The controller asked for a bpp step down not yet handed to the auto bpp.
    bpp_down: bool,
    /// The link's datagram size (vstack#58): a frame's wire bytes follow from it.
    datagram: crate::jxs_link::DatagramSize,
}

impl PaceControl {
    /// vstack#58: the link's datagram size from the next frame on (a frame's wire bytes follow).
    pub fn set_datagram(&mut self, size: crate::jxs_link::DatagramSize) {
        self.datagram = size;
    }

    /// The least time (us) one frame takes on this sender's own link, `None` = its speed unknown.
    fn wire_floor_us(&self) -> Option<u32> {
        self.own_link_mbps
            .filter(|m| *m > 0)
            .map(|m| (self.frame_wire_bytes() * 8 / m as u64) as u32)
    }

    /// One frame's wire bytes at the current geometry and bpp on this link's datagram size.
    fn frame_wire_bytes(&self) -> u64 {
        pace_auto::frame_wire_bytes_sized(self.datagram, self.width, self.height, self.bpp)
    }

    /// `setting_mbps` 0 = automatic; `own_iface` = the socket's interface
    /// (`JxsSocket::local_iface`), read for its speed at once.
    pub fn new(setting_mbps: u32, own_iface: Option<String>) -> Self {
        let mut p = Self {
            setting_mbps,
            own_iface,
            own_link_mbps: None,
            receiver_link_mbps: None,
            width: 0,
            height: 0,
            bpp: 0,
            fps: crate::jxs_link::JXS_FPS as u32,
            congestion_pct: 100,
            current: None,
            congestion: Congestion::default(),
            send_spans_us: std::collections::VecDeque::with_capacity(SEND_SPANS),
            queue_delay_us: None,
            path_delay: PathDelay::default(),
            own_delays: std::collections::VecDeque::with_capacity(OWN_DELAYS),
            own_backlog: false,
            epoch: 0,
            last_steps_100ns: None,
            last_report_seq: None,
            last_report_epoch: None,
            bpp_down: false,
            datagram: crate::jxs_link::DatagramSize::DEFAULT,
        };
        p.refresh_own_link();
        p
    }

    /// Re-read the own link's speed (sysfs, once a second from the packet thread).
    pub fn refresh_own_link(&mut self) {
        self.own_link_mbps = self
            .own_iface
            .as_deref()
            .and_then(crate::jxs_link::link_speed::link_speed_mbps);
    }

    /// The own link as given (tests; a stand-in for the sysfs read).
    pub fn set_own_link(&mut self, mbps: Option<u32>) {
        self.own_link_mbps = mbps;
    }

    /// A receiver report at `now_s` (the caller's seconds): a version-2 report names its link (0 =
    /// it does not know it: the safe start again; a version-1 report never does) and its delay
    /// signal, which the congestion control judges against this sender's recent send spans.
    pub fn on_report(&mut self, r: &ReceiverReport, now_s: f64) {
        if self.last_report_seq == Some(r.seq) {
            // a duplicated datagram: judged once (review round 3)
            return;
        }
        self.last_report_seq = Some(r.seq);
        self.receiver_link_mbps = (r.link_mbps > 0).then_some(r.link_mbps);
        let own = self.own_delay_mean_us(r);
        let delay_unjudged = r.delay_mean_us.is_some() && own == OwnMean::Unjudged;
        self.queue_delay_us = match (r.delay_mean_us, own) {
            (Some(rx), OwnMean::Judged(own)) => self.path_delay.update(rx as i64, own),
            _ => None,
        };
        let mut spans: Vec<u32> = self.send_spans_us.iter().copied().collect();
        spans.sort_unstable();
        // the send span is when send() returned; the wire may be slower: a sender on its own
        // slower NIC (a 1 GbE cambox at 8 bpp: ~18 ms of wire for a ~14 ms encode) is never read as
        // a stretched path (review round 1)
        let wire_floor_us = self.wire_floor_us();
        // a sender at LINE RATE has its own NIC as the bottleneck by construction (and on a cambox
        // NDI goes out ahead of JPEG XS in the egress tree's priority band): no stretch is judged
        // there, the queuing delay still covers the path (review round 2)
        let line_rate = self.current.is_some_and(|d| d.mbps == 0);
        let own_backlog_100ns = self.own_backlog_in_window_100ns(r.last_timecode_100ns);
        let send_span_us = (!spans.is_empty() && !line_rate)
            .then(|| spans[(spans.len() - 1) / 2].max(wire_floor_us.unwrap_or(0)));
        let before = self.congestion.state();
        let step = self.congestion.on_report(
            &PathReport {
                seq: r.seq,
                queue_delay_us: self.queue_delay_us,
                recv_span_us: r.span_p50_us,
                send_span_us,
                lost_slices: r.lost_slices,
                delay_unjudged,
                // the stretch's base per bpp; the SAFE START's frame-spread pace is not the
                // steady regime (live 30.10.2026: its spans set a base the receiver-link pace
                // never reaches again). The frame-spread pace of a known slower link (vstack #18)
                // is: constant within a bpp, it changes with the bpp, whose base is its own
                stretch_regime: Some(self.bpp),
                stretch_mode: match self.current.map(|d| d.source) {
                    None | Some(pace_auto::PaceSource::StartSpread) => StretchMode::Skip,
                    Some(_) => StretchMode::Base,
                },
                own_backlog: own_backlog_100ns > self.frame_interval_100ns(),
            },
            now_s,
        );
        self.bpp_down |= step.bpp_down;
        self.congestion_pct = self.congestion.factor_pct();
        if step.changed
            || step.bpp_down
            || step.held
            || (step.state != before && step.state == PathState::Overuse)
        {
            tracing::info!(
                "jxs send: path {} (queue_ms={} span_rx/tx_ms={}/{} lost_slices={}) -- pace factor {} %{} fired={} own_backlog_ms={:.1} held={} (issue 1387)",
                step.state,
                self.queue_delay_us.map_or("-".to_string(), |q| format!("{:.1}", q as f64 / 1000.0)),
                r.span_p50_us.map_or("-".to_string(), |q| format!("{:.1}", q as f64 / 1000.0)),
                send_span_us.map_or("-".to_string(), |q| format!("{:.1}", q as f64 / 1000.0)),
                r.lost_slices,
                self.congestion_pct,
                if step.bpp_down { ", asks the auto bpp for a step down" } else { "" },
                step.fired,
                own_backlog_100ns as f64 / 10_000.0,
                if step.held { "own-backlog" } else { "-" },
            );
        }
    }

    /// One frame interval (100 ns).
    fn frame_interval_100ns(&self) -> i64 {
        10_000_000 / self.fps.max(1) as i64
    }

    /// The largest own backlog of the frames in the report's window ([`OWN_BACKLOG_WINDOW_100NS`]
    /// up to `newest`), 100 ns (0 = none).
    fn own_backlog_in_window_100ns(&self, newest: u64) -> i64 {
        self.own_delays
            .iter()
            .filter(|(tc, _, _, _)| *tc <= newest && *tc + OWN_BACKLOG_WINDOW_100NS > newest)
            .map(|(_, _, _, b)| *b)
            .max()
            .unwrap_or(0)
    }

    /// This sender's own MEAN delay (us) over the frames the report's second covers: timecodes in
    /// (newest - 1 s, newest] (about 30 frames, the receiver's set of the period give or take a
    /// frame: it finalizes a frame one frame late, which moves a mean by that frame over 30).
    /// `Unknown` = none of them known; `Unjudged` = the window is not the SAME step epoch as the
    /// previous report's (review round 3): across a sender wall step the two ends' frame sets
    /// differ by up to the step's worth of frames, each of them carrying the step, so the means
    /// disagree by up to the step; that report and the next one are not judged (the congestion
    /// control holds, the path delay's history is not touched).
    fn own_delay_mean_us(&mut self, r: &ReceiverReport) -> OwnMean {
        let newest = r.last_timecode_100ns;
        let window = || {
            self.own_delays
                .iter()
                .filter(move |(tc, _, _, _)| *tc <= newest && *tc + 10_000_000 > newest)
        };
        let first = window().next().map(|(_, _, e, _)| *e);
        let one_epoch = first.filter(|e| window().all(|(_, _, x, _)| x == e));
        let judged = one_epoch.is_some() && one_epoch == self.last_report_epoch;
        self.last_report_epoch = one_epoch;
        if first.is_none() {
            return OwnMean::Unknown;
        }
        if !judged {
            return OwnMean::Unjudged;
        }
        let (sum, n) = window().fold((0i128, 0i128), |(s, n), (_, d, _, _)| {
            (s + *d as i128, n + 1)
        });
        OwnMean::Judged((sum / n.max(1) / 10) as i64)
    }

    /// A frame's first send: its timecode, the wall clock minus its own steps and those steps
    /// (`WallSteps::steps_100ns`, read once: wall = `realtime_100ns() - steps`), all 100 ns.
    pub fn on_first_send(&mut self, timecode_100ns: u64, wall_100ns: i64, steps_100ns: i64) {
        if timecode_100ns == 0 {
            return;
        }
        let delay = wall_100ns - timecode_100ns.min(i64::MAX as u64) as i64;
        if let Some(prev) = self.last_steps_100ns {
            if (steps_100ns - prev).abs() > OWN_STEP_100NS {
                self.epoch += 1;
            }
        }
        self.last_steps_100ns = Some(steps_100ns);
        if self.own_delays.len() == OWN_DELAYS {
            self.own_delays.pop_front();
        }
        // the sender's own quiet delay: the least of its step epoch (a step moves the delay)
        let quiet = self
            .own_delays
            .iter()
            .filter(|(_, _, e, _)| *e == self.epoch)
            .map(|(_, d, _, _)| *d)
            .fold(delay, i64::min);
        let backlog = delay - quiet;
        let interval = self.frame_interval_100ns();
        if backlog > interval {
            self.own_backlog = true;
        } else if backlog < interval / 4 {
            self.own_backlog = false;
        }
        self.own_delays
            .push_back((timecode_100ns, delay, self.epoch, backlog));
    }

    /// One whole frame's send span (first send -> last send, ms).
    pub fn on_wire(&mut self, wire_ms: f64) {
        if self.send_spans_us.len() == SEND_SPANS {
            self.send_spans_us.pop_front();
        }
        self.send_spans_us
            .push_back((wire_ms * 1000.0).clamp(0.0, u32::MAX as f64) as u32);
    }

    /// Whether the congestion control asked for a bpp step down since the last call (once).
    pub fn take_bpp_down(&mut self) -> bool {
        std::mem::take(&mut self.bpp_down)
    }

    /// The congestion controller's pace factor (`crate::jxs_congestion`), in percent.
    pub fn set_congestion_pct(&mut self, pct: u32) {
        self.congestion_pct = pct;
    }

    /// The frames now being sent.
    pub fn on_frames(&mut self, width: u32, height: u32, bpp: u32) {
        self.width = width;
        self.height = height;
        self.bpp = bpp;
    }

    /// The decision for what is known now: no congestion factor while the sender drains its own
    /// backlog (module doc, vstack#121).
    pub fn decision(&self) -> PaceDecision {
        pace_auto::decide(&PaceInputs {
            setting_mbps: self.setting_mbps,
            own_link_mbps: self.own_link_mbps,
            receiver_link_mbps: self.receiver_link_mbps,
            frame_wire_bytes: self.frame_wire_bytes(),
            fps: self.fps,
            congestion_pct: if self.own_backlog {
                100
            } else {
                self.congestion_pct
            },
        })
    }

    /// The newest frame's own backlog (100 ns, 0 = none).
    fn newest_own_backlog_100ns(&self) -> i64 {
        self.own_delays.back().map_or(0, |(_, _, _, b)| *b)
    }

    /// The decision when it differs from the one in force (the first call always answers),
    /// logged once; `None` = keep the running schedule.
    pub fn changed(&mut self) -> Option<PaceDecision> {
        let d = self.decision();
        if self.current == Some(d) {
            return None;
        }
        let from = self.current.map_or(0, |c| c.mbps);
        self.current = Some(d);
        tracing::info!(
            "jxs send: pace {from} -> {} Mb/s of wire ({}; receiver link {} Mb/s, own link {} Mb/s on {}; 0 = line rate / unknown) own_backlog_ms={:.1} (issue 1387)",
            d.mbps,
            d.source,
            self.receiver_link_mbps.unwrap_or(0),
            self.own_link_mbps.unwrap_or(0),
            self.own_iface.as_deref().unwrap_or("-"),
            self.newest_own_backlog_100ns() as f64 / 10_000.0,
        );
        Some(d)
    }

    /// The status line's pace fields.
    pub fn fill(&self, w: &mut crate::jxs_link::SendWindow) {
        let d = self.current.unwrap_or_default();
        w.pace_mbps = d.mbps;
        w.pace_source = d.source;
        w.rx_link_mbps = self.receiver_link_mbps.unwrap_or(0);
        w.own_link_mbps = self.own_link_mbps.unwrap_or(0);
        w.path_state = self.congestion.state();
        w.congestion_pct = self.congestion_pct;
        w.queue_delay_us = self.queue_delay_us;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jxs_link::pace_auto::PaceSource;

    impl PaceControl {
        /// A report with a fresh seq each time (the tests here judge the link, not the path).
        fn on_report_t(&mut self, r: &ReceiverReport) {
            let seq = rand_seq();
            self.on_report(&ReceiverReport { seq, ..*r }, 0.0);
        }
    }

    fn rand_seq() -> u32 {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(1000);
        N.fetch_add(1, Ordering::Relaxed)
    }

    fn report(link: u32) -> ReceiverReport {
        ReceiverReport {
            camera_id: 100,
            link_mbps: link,
            ..ReceiverReport::default()
        }
    }

    /// The strih output on 10 GbE to a stream box on 1 GbE: the safe start until the first
    /// report, then the frame spread under the reported link (vstack #18), the link's 90 % once the
    /// spread passes it, line rate when the receiver moves to a faster port, and back to the safe
    /// start when a report says the link is unknown.
    #[test]
    fn the_pace_follows_the_receivers_report_and_changes_once_per_change() {
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 4);
        let start = p.changed().expect("the first decision");
        assert_eq!(start.source, PaceSource::StartSpread);
        assert_eq!(start.mbps, 579);
        assert_eq!(p.changed(), None, "nothing new: the schedule stays");
        p.on_report_t(&report(1000));
        assert_eq!(
            p.changed(),
            Some(PaceDecision {
                mbps: 362,
                source: PaceSource::FrameSpread
            })
        );
        // a bpp step moves the spread (vstack #23: each frame over 80 % of its interval)
        p.on_frames(1920, 1080, 8);
        assert_eq!(
            p.changed(),
            Some(PaceDecision {
                mbps: 721,
                source: PaceSource::FrameSpread
            })
        );
        assert_eq!(p.changed(), None);
        p.on_report_t(&report(10_000));
        assert_eq!(p.changed().map(|d| d.source), Some(PaceSource::LineRate));
        p.on_report_t(&report(0));
        let back = p.changed().unwrap();
        assert_eq!(back.source, PaceSource::StartSpread);
        assert_eq!(back.mbps, 1153, "8 bpp spread over half the frame");
        let mut w = crate::jxs_link::SendWindow::default();
        p.on_report_t(&report(2500));
        p.changed();
        p.fill(&mut w);
        assert_eq!(
            (w.pace_mbps, w.pace_source, w.rx_link_mbps, w.own_link_mbps),
            (721, PaceSource::FrameSpread, 2500, 10_000)
        );
    }

    /// A 1 GbE cambox to the 10 GbE strih: line rate as soon as the strih reports (the owner's
    /// camera choice), and an explicit setting overrides every report.
    #[test]
    fn a_cambox_runs_at_line_rate_and_a_setting_overrides_the_reports() {
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(1000));
        p.on_frames(1920, 1080, 4);
        p.changed();
        p.on_report_t(&report(10_000));
        assert_eq!(
            p.changed(),
            Some(PaceDecision {
                mbps: 0,
                source: PaceSource::LineRate
            })
        );
        let mut fixed = PaceControl::new(700, None);
        fixed.on_report_t(&report(1000));
        assert_eq!(
            fixed.changed(),
            Some(PaceDecision {
                mbps: 700,
                source: PaceSource::Fixed
            })
        );
    }

    /// vstack#58: the own link's floor under a frame's send span follows the link's datagram size
    /// (a jumbo frame carries more parity bytes); an unknown or zero-speed link has none.
    #[test]
    fn the_wire_floor_is_the_frames_wire_bytes_on_the_own_link() {
        use crate::jxs_link::DatagramSize;
        let mut p = PaceControl::new(0, None);
        p.on_frames(1920, 1080, 4);
        assert_eq!(p.wire_floor_us(), None);
        p.set_own_link(Some(0));
        assert_eq!(p.wire_floor_us(), None, "a link of speed 0 is unknown");
        p.set_own_link(Some(1000));
        for size in [DatagramSize::DEFAULT, DatagramSize::JUMBO] {
            p.set_datagram(size);
            let bytes = pace_auto::frame_wire_bytes_sized(size, 1920, 1080, 4);
            assert_eq!(p.wire_floor_us(), Some((bytes * 8 / 1000) as u32), "{size}");
        }
        assert!(
            p.wire_floor_us() > Some(8 * 1920 * 1080 * 4 / 8 / 1000),
            "more than the code alone"
        );
    }

    /// The own link is read from the interface the socket sends on: the loopback has no speed
    /// (unknown), so a receiver link paces whatever this box's NIC is.
    #[test]
    fn an_unknown_own_link_paces_to_the_receiver() {
        let lo = crate::jxs_link::link_speed::iface_name(1);
        let mut p = PaceControl::new(0, lo);
        assert_eq!(p.own_link_mbps, None, "the loopback reports no speed");
        p.on_report_t(&report(1000));
        assert_eq!(p.changed().map(|d| d.mbps), Some(900));
    }

    /// Issue 1387 item 2: a growing queue in the reports lowers the pace through the factor (the
    /// frame spread down to the frame's need), asks the auto bpp for a step once, and clean reports
    /// climb it back.
    #[test]
    fn the_receivers_queue_lowers_the_pace_and_asks_the_auto_bpp_once() {
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        for _ in 0..30 {
            p.on_wire(19.7);
        }
        const TC: u64 = 17_617_300_000_000_000;
        // this sender's own delay: 2 ms after each timecode; the receiver's clock 1 s ahead
        let feed = |p: &mut PaceControl, seq: u32| {
            for k in 0..30u64 {
                let tc = TC + (seq as u64 * 30 + k) * 333_333;
                p.on_first_send(tc, tc as i64 + 20_000, 0);
            }
            TC + (seq as u64 * 30 + 29) * 333_333
        };
        let quiet_at = |seq, newest| ReceiverReport {
            seq,
            camera_id: 100,
            frames: 30,
            link_mbps: 1000,
            last_timecode_100ns: newest,
            delay_mean_us: Some(1_000_000 + 2_000 + 300),
            delay_spread_us: Some(500),
            span_p50_us: Some(19_900),
            ..ReceiverReport::default()
        };
        let newest = feed(&mut p, 0);
        let quiet = |seq| quiet_at(seq, newest);
        // the first report only notes the window's step epoch (review round 3): not judged
        p.on_report(&quiet(0), 0.5);
        assert_eq!(p.queue_delay_us, None);
        p.on_report(&quiet(1), 1.0);
        // vstack #23: the frame spread under the 1 GbE link, 8 bpp
        assert_eq!(p.changed().map(|d| d.mbps), Some(721));
        let queued = |seq| ReceiverReport {
            delay_mean_us: Some(1_000_000 + 2_000 + 7_300),
            delay_spread_us: Some(5_000),
            ..quiet(seq)
        };
        p.on_report(&queued(2), 2.0);
        assert!(
            p.take_bpp_down(),
            "a delay overuse asks the auto bpp at once"
        );
        assert!(!p.take_bpp_down(), "taken");
        // 721 x 85 % = 612, held at the frame's need, 634
        assert_eq!(
            p.changed().map(|d| (d.mbps, d.source)),
            Some((634, pace_auto::PaceSource::Congestion))
        );
        p.on_report(&queued(3), 2.5);
        assert!(!p.take_bpp_down(), "not again within the settle time");
        let mut w = crate::jxs_link::SendWindow::default();
        p.fill(&mut w);
        assert_eq!(
            (w.path_state, w.congestion_pct, w.queue_delay_us),
            (PathState::Overuse, 72, Some(7_000))
        );
        for k in 4..60 {
            p.on_report(&quiet(k), k as f64);
        }
        assert_eq!(
            p.changed().map(|d| (d.mbps, d.source)),
            Some((721, pace_auto::PaceSource::FrameSpread))
        );
        // a stretched arrival against this sender's own send span is overuse too
        p.on_report(
            &ReceiverReport {
                span_p50_us: Some(26_000),
                ..quiet(70)
            },
            70.0,
        );
        let mut w = crate::jxs_link::SendWindow::default();
        p.fill(&mut w);
        assert_eq!(w.path_state, PathState::Overuse);
    }

    /// Review round 1: a 1 GbE cambox at line rate whose NIC needs longer than its encoder (8 bpp:
    /// ~18 ms of wire for a ~14 ms encode) is not a stretched path, and its capture phase sawtooth
    /// (the sender's own delay wandering and jumping a slot) is not a queue: it stays clean, at line
    /// rate, at 8 bpp. Review round 2: the receiver's frame set is one frame off the sender's (it
    /// finalizes a frame one frame late) and the slot crossing lands at frame 15 of a report: a
    /// MEAN moves by one frame's difference over 30, a p50 would have moved by the whole slot.
    #[test]
    fn a_line_rate_cambox_with_a_phase_sawtooth_stays_clean() {
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(1000));
        p.on_frames(1920, 1080, 8);
        const TC: u64 = 17_617_300_000_000_000;
        const FRAME: u64 = 333_333;
        // the capture phase in its 60 fps slot (100 ns): +40 us a frame, back a slot when it
        // crosses the edge -- at frame 15 of report 3 (j = 105), and again 416 frames later
        let phase = |j: i64| (((j - 105) * 400).rem_euclid(166_667)) + 20_000;
        let tc = |j: i64| TC + j as u64 * FRAME;
        let mut j = 0i64;
        for seq in 0..60u32 {
            let last = (seq as i64) * 30 + 29;
            while j <= last {
                p.on_first_send(tc(j), tc(j) as i64 + phase(j), 0);
                p.on_wire(13.8);
                j += 1;
            }
            // the receiver's set: frames last-30 ..= last-1 (it heard `last` but finalizes it next
            // period), each 3 ms of path later than the sender's own delay
            let rx_sum: i64 = (last - 30..last).map(|k| phase(k) + 30_000).sum();
            p.on_report(
                &ReceiverReport {
                    seq,
                    camera_id: 5,
                    frames: 30,
                    link_mbps: 10_000,
                    last_timecode_100ns: tc(last),
                    delay_mean_us: Some((rx_sum / 30 / 10) as i32),
                    delay_spread_us: Some(1_200),
                    // the receiver sees the wire span: 18 ms
                    span_p50_us: Some(18_100),
                    ..ReceiverReport::default()
                },
                seq as f64,
            );
            assert!(!p.take_bpp_down(), "report {seq}: never a congestion step");
            let mut w = crate::jxs_link::SendWindow::default();
            p.changed();
            p.fill(&mut w);
            assert_ne!(w.path_state, PathState::Overuse, "report {seq}");
            assert!(
                w.queue_delay_us.unwrap_or(0) < 1_000,
                "report {seq}: queue {:?}",
                w.queue_delay_us
            );
            assert_eq!(
                (w.pace_mbps, w.pace_source),
                (0, pace_auto::PaceSource::LineRate)
            );
        }
    }

    /// Review round 3: a small sender wall step (30 ms, under any delay-jump heuristic) mid-report,
    /// with the receiver's frame set one frame off the sender's window, never reads as a queue:
    /// the sender knows its own steps (`WallSteps`), so every step starts a new epoch. And a
    /// duplicated report datagram is handled once.
    #[test]
    fn a_small_own_wall_step_is_never_judged_and_a_duplicate_report_once() {
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        for _ in 0..30 {
            p.on_wire(19.7);
        }
        const TC: u64 = 17_617_300_000_000_000;
        const FRAME: i64 = 333_333;
        // the sender's wall steps +30 ms at frame 15 of report 3 (j = 105): its timecodes jump,
        // its own delay (wall minus steps) does not
        let step = |j: i64| if j >= 105 { 300_000 } else { 0 };
        let tc = |j: i64| (TC as i64 + j * FRAME + step(j)) as u64;
        let mut j = 0i64;
        let mut queued = Vec::new();
        for seq in 0..10u32 {
            let last = seq as i64 * 30 + 29;
            while j <= last {
                p.on_first_send(tc(j), tc(j) as i64 + 20_000, step(j));
                j += 1;
            }
            // the receiver: its frames last-30 ..= last-1, each 3 ms of path after the own delay;
            // the arrival is on ITS wall, which did not step: arrival - timecode moves with the step
            let rx_sum: i64 = (last - 30..last).map(|k| 20_000 + 30_000 - step(k)).sum();
            let r = ReceiverReport {
                seq,
                camera_id: 100,
                frames: 30,
                link_mbps: 1000,
                last_timecode_100ns: tc(last),
                delay_mean_us: Some((1_000_000 * 10 + rx_sum / 30) as i32 / 10),
                delay_spread_us: Some(500),
                span_p50_us: Some(19_900),
                ..ReceiverReport::default()
            };
            p.on_report(&r, seq as f64);
            queued.push(p.queue_delay_us);
            assert!(!p.take_bpp_down(), "report {seq}: never a congestion step");
            assert!(
                p.queue_delay_us.unwrap_or(0) < 1_000,
                "report {seq}: queue {:?}",
                p.queue_delay_us
            );
            if seq == 0 {
                // the duplicate of the first (unjudged) report stays unjudged
                p.on_report(&r, 0.5);
                assert_eq!(p.queue_delay_us, None, "a duplicate is handled once");
            }
        }
        // the step report (3) and the next one (4) are not judged, the rest are
        assert_eq!(queued[3], None);
        assert_eq!(queued[4], None);
        assert!(queued[6].is_some());
    }

    /// vstack#121: a cut the congestion control holds for a REAL queue stays in force, but while
    /// the sender is behind its own frames (more than a frame interval over its quiet own delay)
    /// the pace applies no factor and the frame spread drains the backlog; under a quarter interval
    /// the cut is back. A smaller own delay jitter is no backlog, and an own wall step (its own
    /// delay jumps with the step) is not one either.
    #[test]
    fn a_real_cut_is_lifted_only_while_the_sender_drains_its_own_backlog() {
        const TC: u64 = 17_617_300_000_000_000;
        const FRAME: u64 = 333_333;
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        for _ in 0..30 {
            p.on_wire(26.7);
        }
        let mut k = 0u64;
        // frames with this own delay (us) over the quiet 4 ms; the wall steps `steps` (100 ns)
        let mut send = |p: &mut PaceControl, extra_us: i64, steps: i64| {
            let tc = TC + k * FRAME;
            k += 1;
            p.on_first_send(tc, tc as i64 + (4_000 + extra_us) * 10 - steps, steps);
            tc
        };
        let mut newest = 0;
        for _ in 0..60 {
            newest = send(&mut p, 0, 0);
        }
        let report = |seq, newest, queue_us: i32| ReceiverReport {
            seq,
            camera_id: 100,
            frames: 30,
            link_mbps: 1000,
            last_timecode_100ns: newest,
            delay_mean_us: Some(1_000_000 + 4_000 + 400 + queue_us),
            delay_spread_us: Some(500),
            span_p50_us: Some(26_700),
            ..ReceiverReport::default()
        };
        p.on_report(&report(0, newest, 0), 1.0);
        p.on_report(&report(1, newest, 0), 2.0);
        assert_eq!(p.changed().map(|d| d.mbps), Some(721));
        // a real queue (both ends' frames alike): cut to the frame's need
        p.on_report(&report(2, newest, 6_000), 3.0);
        assert_eq!(
            p.changed().map(|d| (d.mbps, d.source)),
            Some((634, pace_auto::PaceSource::Congestion))
        );
        // jitter under a frame interval is no backlog
        send(&mut p, 30_000, 0);
        assert_eq!(p.changed(), None, "30 ms late: still the cut");
        send(&mut p, 0, 0);
        // the host stalls: 130 ms behind, then draining ~3.5 ms a frame
        send(&mut p, 130_000, 0);
        assert_eq!(
            p.changed().map(|d| (d.mbps, d.source)),
            Some((721, pace_auto::PaceSource::FrameSpread)),
            "behind itself: the frame spread drains it"
        );
        assert_eq!(p.congestion.factor_pct(), 85, "the cut itself is kept");
        for extra in [100_000, 60_000, 30_000, 9_000] {
            send(&mut p, extra, 0);
            assert_eq!(p.changed(), None, "{extra} us behind: still draining");
        }
        send(&mut p, 5_000, 0);
        assert_eq!(
            p.changed().map(|d| (d.mbps, d.source)),
            Some((634, pace_auto::PaceSource::Congestion)),
            "drained under a quarter interval: the cut is back"
        );
        // the sender's wall steps back 200 ms: its own delay jumps with it, a new step epoch
        let step = -2_000_000;
        send(&mut p, 0, step);
        send(&mut p, 0, step);
        assert_eq!(p.changed(), None, "an own wall step is no backlog");
    }

    /// What one frame did in [`run_host_stall`]: when it was ready, when its first send left, its
    /// send span and the pace it ran at (us, Mb/s).
    #[derive(Debug, Clone, Copy)]
    struct SimFrame {
        tc: u64,
        ready_us: f64,
        start_us: f64,
        wire_us: f64,
        pace_mbps: u32,
    }

    /// vstack#121: the strih program sender (8 bpp, 10 GbE into stream's 1 GbE) on a CLEAN path,
    /// its host stalled once for `stall_us` at `stall_at_us`. Modelled as measured on strih-snv
    /// (21.12.2026): a frame's first slice is ready 4 ms after its timecode, its sends take its
    /// bytes at the pace plus ~3 ms of the packet thread's own lateness (`wire_ms_avg` 29-30 at 721
    /// Mb/s, where the bytes alone take 26.7 ms), and a frame waits for the one before it. The
    /// receiver reports once a second over the frames FINISHED in its second, by arrival, so a
    /// period holds fewer frames during a stall and more while the sender catches up; the sender
    /// judges each report with its own frames of the newest second by timecode. Reports reach the
    /// sender 1 ms after they are sent, `phase_us` into each second.
    fn run_host_stall(stall_at_us: f64, stall_us: f64, phase_us: f64) -> Vec<SimFrame> {
        const TC: u64 = 17_617_300_000_000_000;
        const FRAME_US: f64 = 1_000_000.0 / 30.0;
        const READY_US: f64 = 4_000.0;
        const LATENESS_US: f64 = 3_000.0;
        const PATH_US: f64 = 400.0;
        const RX_AHEAD_US: f64 = 1_000_000.0;
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        let bytes = pace_auto::frame_wire_bytes(1920, 1080, 8) as f64;
        let mut frames: Vec<SimFrame> = Vec::new();
        let mut pace = 0u32;
        let mut end_prev = 0.0f64;
        let mut next_report = 1u32;
        let report_at = |j: u32| j as f64 * 1_000_000.0 + phase_us;
        for k in 0..(20 * 30) {
            let ready = k as f64 * FRAME_US + READY_US;
            let mut start = ready.max(end_prev);
            if (stall_at_us..stall_at_us + stall_us).contains(&start) {
                start = stall_at_us + stall_us;
            }
            // the reports the sender has read by this frame's start
            while report_at(next_report) + 1_000.0 <= start {
                let (from, to) = (report_at(next_report - 1), report_at(next_report));
                let period: Vec<&SimFrame> = frames
                    .iter()
                    .filter(|f| (from..to).contains(&(f.start_us + f.wire_us + PATH_US)))
                    .collect();
                let n = period.len() as f64;
                let mut spans: Vec<u32> = period.iter().map(|f| f.wire_us as u32).collect();
                spans.sort_unstable();
                let delay =
                    |f: &&SimFrame| RX_AHEAD_US + f.start_us + PATH_US - (f.tc - TC) as f64 / 10.0;
                let r = ReceiverReport {
                    seq: next_report,
                    camera_id: 100,
                    frames: period.len() as u32,
                    link_mbps: 1000,
                    last_timecode_100ns: period.iter().map(|f| f.tc).max().unwrap_or(0),
                    delay_mean_us: (n > 0.0)
                        .then(|| (period.iter().map(delay).sum::<f64>() / n) as i32),
                    delay_spread_us: (n > 0.0).then_some(500),
                    span_p50_us: spans.get(spans.len().saturating_sub(1) / 2).copied(),
                    ..ReceiverReport::default()
                };
                p.on_report(&r, to / 1e6);
                next_report += 1;
            }
            p.on_frames(1920, 1080, 8);
            if let Some(d) = p.changed() {
                pace = d.mbps;
            }
            let wire = bytes * 8.0 / pace as f64 + LATENESS_US;
            let tc = TC + k * 333_333;
            p.on_wire(wire / 1000.0);
            p.on_first_send(tc, TC as i64 + (start * 10.0) as i64, 0);
            frames.push(SimFrame {
                tc,
                ready_us: ready,
                start_us: start,
                wire_us: wire,
                pace_mbps: pace,
            });
            end_prev = start + wire;
        }
        frames
    }

    /// vstack#121 (strih-snv 21.12.2026, v1.9.20): one ~130 ms stall of the sender's own host on a
    /// clean path. The frames it held back leave back to back, so the receiver's second holds
    /// other frames than the sender's own second: their means differ by a share of the backlog,
    /// over the 4 ms queue bound, and the congestion control read "overuse". It cut the pace to
    /// the frame's need (634 Mb/s at 8 bpp), where the packet thread's own lateness leaves no
    /// slack, so the backlog the stall left never drained (15-30 s of a full queue live, 2 frames
    /// dropped behind the pool). The owner (camera-box#1637, 21.12.2026) keeps the bpp steps: a
    /// step may come, but the pace must keep the frame spread while the sender drains its own
    /// backlog, and the queue is gone within ~2 s.
    #[test]
    fn a_host_stall_on_a_clean_path_drains_its_backlog_at_the_frame_spread() {
        let stall_at = 10_300_000.0;
        let stall = 130_000.0;
        for phase in [0.0, 250_000.0, 500_000.0, 750_000.0] {
            let frames = run_host_stall(stall_at, stall, phase);
            let wait = |f: &SimFrame| f.start_us - f.ready_us;
            assert!(
                frames
                    .iter()
                    .filter(|f| (5_000_000.0..stall_at).contains(&f.start_us))
                    .all(|f| wait(f) < 1.0 && f.pace_mbps == 721),
                "phase {phase}: the quiet sender keeps up at the frame spread"
            );
            let worst = frames.iter().map(wait).fold(0.0, f64::max);
            assert!(worst >= 100_000.0, "phase {phase}: the stall queues frames");
            for f in frames.iter().filter(|f| f.start_us >= stall_at) {
                assert!(
                    wait(f) < 1.0 || f.pace_mbps >= 721,
                    "phase {phase}: a frame {:.1} ms behind ran at {} Mb/s, under the frame \
                     spread: the backlog cannot drain",
                    wait(f) / 1000.0,
                    f.pace_mbps
                );
            }
            let late = frames
                .iter()
                .filter(|f| f.start_us >= stall_at + stall + 2_000_000.0)
                .map(wait)
                .fold(0.0, f64::max);
            assert!(
                late < 1.0,
                "phase {phase}: the queue is gone 2 s after the stall, still {:.1} ms behind",
                late / 1000.0
            );
        }
    }
}
