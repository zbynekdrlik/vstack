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
//! a frame that waited in the sender's own queue more than one frame interval (from its submit to
//! the packet thread taking it, [`PaceControl::on_frame_taken`]: its host stalled, the frames
//! behind it queued) puts the sender in backlog until a frame waits under a quarter interval. The
//! interval is the 30 fps one (`JXS_FPS`, 33.3 ms) on every link, like the rest of the pace: a link
//! emitting at 25 fps (every frame sent, 40 ms apart) enters the backlog a little early, which only
//! lifts a cut sooner (review round 5). Meanwhile
//! the pace applies no congestion factor: the frame spread's 20 % slack is what drains the backlog.
//! A report whose window holds such a wait holds a queue-only overuse (`crate::jxs_congestion`
//! module doc). Only the wait the pace can drain counts: a delay before the sender (OBS's render,
//! the hand-off, the encode) moves no queue here.
//!
//! **The cut never goes below what this sender sustains** (vstack#121): each paced frame's send
//! span minus the time of the bytes that left on the pace within it (its own and any resend's,
//! counted by the schedule, so neither the frame's real size nor a resend skews it) is the packet
//! thread's own lateness (~3 ms on strih-snv). The floor of a cut
//! ([`pace_auto::sender_need_mbps`]) counts its MEAN over the last second: keeping up depends on
//! the mean time a frame takes, and a p50 hid a right-skewed lateness (review round 3: 1.5 ms on
//! four frames and 17 ms on the fifth read 1.5 ms, and the sawtooth came back). At the plain
//! frame's need (1.1x) such a sender filled its whole interval: a backlog never drained, and on a
//! download the backlog lifted the cut, drained, and the cut came back, a sawtooth. The floor takes
//! the mean at a report and only once it moved more than [`LATENESS_STEP_US`]: a cut held at its
//! floor keeps its pace through the packet thread's jitter (~26 Mb/s a ms at 8 bpp).

use crate::jxs_congestion::{
    Congestion, CongestionStep, PathDelay, PathReport, PathState, StretchMode,
};
use crate::jxs_link::pace_auto::{self, PaceDecision, PaceInputs};
use crate::jxs_link::ReceiverReport;

/// Send spans kept for the path report (one second of frames at 30 fps).
const SEND_SPANS: usize = 30;
/// Own first-send delays kept (three seconds of frames): a report covers the second before it.
const OWN_DELAYS: usize = 90;
/// Queue waits kept (three seconds of frames): a report's window is its newest two.
const QUEUE_WAITS: usize = 90;
/// A report's own-backlog window: its newest two seconds by timecode (vstack#121). The receiver's
/// second holds the frames FINISHED in it, so its timecodes reach back one second plus the backlog
/// they carried, up to the program link's pool (8 intervals, 267 ms); the rest is margin for a late
/// report. The modelled stalls need 0.3 s (`run_host_stall`, a cut at 0.2 s).
const OWN_BACKLOG_WINDOW_100NS: u64 = 20_000_000;
/// The floor of a cut takes a new lateness only this far from the one in force (us, vstack#121).
const LATENESS_STEP_US: u32 = 500;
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
    /// `JXS_FPS` on every link: the spread, the need and the own backlog's interval assume it.
    fps: u32,
    /// The congestion controller's factor in percent (100 = none).
    congestion_pct: u32,
    current: Option<PaceDecision>,
    /// The delay-based congestion control and what it is fed.
    congestion: Congestion,
    send_spans_us: std::collections::VecDeque<u32>,
    /// Per frame sent at a pace: its send span minus the time of the bytes that left on the pace
    /// within it (us, vstack#121).
    lateness_us: std::collections::VecDeque<i64>,
    /// Per frame: its timecode and its wait in the sender's own queue (100 ns, vstack#121).
    queue_waits: std::collections::VecDeque<(u64, i64)>,
    /// The sender is behind its own frames (module doc, vstack#121): no congestion factor.
    own_backlog: bool,
    /// The status window's longest queue wait a report held (100 ns, each report's window, what
    /// decides a held overuse; `None` = no report judged in the window) and its frames taken in
    /// the own backlog.
    window_report_backlog_100ns: Option<i64>,
    window_backlogged: u64,
    /// The status window's paced frames' lateness (us, the ones the floor counts): sum and count.
    window_lateness_sum_us: i64,
    window_lateness_frames: u64,
    /// The lateness the floor of a cut counts (us, module doc, vstack#121).
    cut_lateness_us: u32,
    /// The newest queuing delay (us): the receiver's delay minus this sender's own ([`PathDelay`]).
    queue_delay_us: Option<u32>,
    path_delay: PathDelay,
    /// Per frame: its timecode, this sender's own delay (first send - timecode, both 100 ns) and
    /// the step epoch it was sent in.
    own_delays: std::collections::VecDeque<(u64, i64, u64)>,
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
            lateness_us: std::collections::VecDeque::with_capacity(SEND_SPANS),
            queue_waits: std::collections::VecDeque::with_capacity(QUEUE_WAITS),
            own_backlog: false,
            window_report_backlog_100ns: None,
            window_backlogged: 0,
            window_lateness_sum_us: 0,
            window_lateness_frames: 0,
            cut_lateness_us: 0,
            queue_delay_us: None,
            path_delay: PathDelay::default(),
            own_delays: std::collections::VecDeque::with_capacity(OWN_DELAYS),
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
        let lateness = self.lateness_mean_us();
        if lateness.abs_diff(self.cut_lateness_us) > LATENESS_STEP_US {
            self.cut_lateness_us = lateness;
        }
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
        let backlog_max_100ns = self.queue_wait_in_window_100ns(r.last_timecode_100ns);
        self.window_report_backlog_100ns =
            Some((self.window_report_backlog_100ns.unwrap_or(0)).max(backlog_max_100ns));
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
                own_backlog: backlog_max_100ns > self.frame_interval_100ns(),
            },
            now_s,
        );
        self.bpp_down |= step.bpp_down;
        self.congestion_pct = self.congestion.factor_pct();
        if logs_step(&step, before) {
            tracing::info!(
                "jxs send: path {} (queue_ms={} span_rx/tx_ms={}/{} lost_slices={}) -- pace factor {} %{} fired={} own_backlog_ms_max={:.1} held={} (issue 1387)",
                step.state,
                self.queue_delay_us.map_or("-".to_string(), |q| format!("{:.1}", q as f64 / 1000.0)),
                r.span_p50_us.map_or("-".to_string(), |q| format!("{:.1}", q as f64 / 1000.0)),
                send_span_us.map_or("-".to_string(), |q| format!("{:.1}", q as f64 / 1000.0)),
                r.lost_slices,
                self.congestion_pct,
                if step.bpp_down { ", asks the auto bpp for a step down" } else { "" },
                step.fired,
                backlog_max_100ns as f64 / 10_000.0,
                if step.held { "own-backlog" } else { "-" },
            );
        }
    }

    /// One 30 fps frame interval (`JXS_FPS`, 100 ns), whatever the link's emit rate (module doc).
    fn frame_interval_100ns(&self) -> i64 {
        10_000_000 / self.fps.max(1) as i64
    }

    /// The longest queue wait of the frames in the report's window ([`OWN_BACKLOG_WINDOW_100NS`]
    /// up to `newest`), 100 ns (0 = none).
    fn queue_wait_in_window_100ns(&self, newest: u64) -> i64 {
        self.queue_waits
            .iter()
            .filter(|(tc, _)| *tc <= newest && *tc + OWN_BACKLOG_WINDOW_100NS > newest)
            .map(|(_, w)| *w)
            .max()
            .unwrap_or(0)
    }

    /// The packet thread takes a frame that waited `wait_100ns` in the sender's own queue since its
    /// submit (vstack#121): the wait first, then the pace decision for that frame, which the wait
    /// can move. The only public way in (`on_queue_wait` and `changed` are private), so the
    /// order is fixed.
    pub fn on_frame_taken(&mut self, timecode_100ns: u64, wait_100ns: i64) -> Option<PaceDecision> {
        self.on_queue_wait(timecode_100ns, wait_100ns);
        self.changed()
    }

    /// A frame the packet thread takes now: its timecode and how long it waited in the sender's own
    /// queue since its submit (100 ns, vstack#121). Before the pace decision of that frame.
    fn on_queue_wait(&mut self, timecode_100ns: u64, wait_100ns: i64) {
        let interval = self.frame_interval_100ns();
        if wait_100ns > interval {
            self.own_backlog = true;
        } else if wait_100ns < interval / 4 {
            self.own_backlog = false;
        }
        self.window_backlogged += self.own_backlog as u64;
        if self.queue_waits.len() == QUEUE_WAITS {
            self.queue_waits.pop_front();
        }
        self.queue_waits
            .push_back((timecode_100ns, wait_100ns.max(0)));
    }

    /// The newest frame's queue wait (100 ns, 0 = none).
    fn newest_queue_wait_100ns(&self) -> i64 {
        self.queue_waits.back().map_or(0, |(_, w)| *w)
    }

    /// The packet thread's own lateness (us): the MEAN over the recent paced frames of their send
    /// span beyond the paced bytes' time, never below 0 (none known = 0).
    fn lateness_mean_us(&self) -> u32 {
        let n = self.lateness_us.len() as i64;
        if n == 0 {
            return 0;
        }
        let sum = (self.lateness_us.iter()).fold(0i64, |a, l| a.saturating_add(*l));
        (sum / n).clamp(0, u32::MAX as i64) as u32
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
                .filter(move |(tc, _, _)| *tc <= newest && *tc + 10_000_000 > newest)
        };
        let first = window().next().map(|(_, _, e)| *e);
        let one_epoch = first.filter(|e| window().all(|(_, _, x)| x == e));
        let judged = one_epoch.is_some() && one_epoch == self.last_report_epoch;
        self.last_report_epoch = one_epoch;
        if first.is_none() {
            return OwnMean::Unknown;
        }
        if !judged {
            return OwnMean::Unjudged;
        }
        let (sum, n) = window().fold((0i128, 0i128), |(s, n), (_, d, _)| (s + *d as i128, n + 1));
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
        self.own_delays
            .push_back((timecode_100ns, delay, self.epoch));
    }

    /// One whole frame's send span (first send -> last send, ms), sent at the decision in force,
    /// and the wire bytes that left on its pace within that span (`SliceSent::paced_span_bytes`):
    /// at a pace, the span beyond their time is the packet thread's lateness (vstack#121). A frame
    /// smaller than `Self::frame_wire_bytes` or a resend between its sends counts as what left.
    /// A frame later than one interval counts too: it cost the packet thread that time (review
    /// round 5: left out, a recurring 36-40 ms spike sawed the pace).
    pub fn on_wire(&mut self, wire_ms: f64, paced_wire_bytes: u64) {
        if self.send_spans_us.len() == SEND_SPANS {
            self.send_spans_us.pop_front();
        }
        let span_us = (wire_ms * 1000.0).clamp(0.0, u32::MAX as f64) as u32;
        self.send_spans_us.push_back(span_us);
        let Some(mbps) = self.current.map(|d| d.mbps).filter(|m| *m > 0) else {
            return;
        };
        let bytes_us =
            (paced_wire_bytes.saturating_mul(8) / mbps as u64).min(i64::MAX as u64) as i64;
        let late_us = span_us as i64 - bytes_us;
        if self.lateness_us.len() == SEND_SPANS {
            self.lateness_us.pop_front();
        }
        self.lateness_us.push_back(late_us);
        self.window_lateness_sum_us = self.window_lateness_sum_us.saturating_add(late_us);
        self.window_lateness_frames += 1;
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
    /// backlog, and a cut never below what this sender sustains (module doc, vstack#121).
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
            lateness_us: self.cut_lateness_us,
        })
    }

    /// The decision when it differs from the one in force (the first call always answers),
    /// logged once; `None` = keep the running schedule.
    fn changed(&mut self) -> Option<PaceDecision> {
        let d = self.decision();
        if self.current == Some(d) {
            return None;
        }
        let from = self.current.map_or(0, |c| c.mbps);
        self.current = Some(d);
        tracing::info!(
            "jxs send: pace {from} -> {} Mb/s of wire ({}; receiver link {} Mb/s, own link {} Mb/s on {}; 0 = line rate / unknown) own_backlog_ms={:.1} lateness_ms={:.1} (issue 1387)",
            d.mbps,
            d.source,
            self.receiver_link_mbps.unwrap_or(0),
            self.own_link_mbps.unwrap_or(0),
            self.own_iface.as_deref().unwrap_or("-"),
            self.newest_queue_wait_100ns() as f64 / 10_000.0,
            self.cut_lateness_us as f64 / 1000.0,
        );
        Some(d)
    }

    /// The status line's pace fields; the window's own-backlog fields start over.
    pub fn fill(&mut self, w: &mut crate::jxs_link::SendWindow) {
        w.own_backlog_ms_max =
            (self.window_report_backlog_100ns.take()).map(|b| b as f64 / 10_000.0);
        w.own_backlogged = std::mem::take(&mut self.window_backlogged);
        let (sum_us, frames) = (
            std::mem::take(&mut self.window_lateness_sum_us),
            std::mem::take(&mut self.window_lateness_frames),
        );
        w.lateness_ms_avg = (frames > 0).then(|| sum_us as f64 / frames as f64 / 1000.0);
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

/// Whether a judged report gets its log line (vstack#121): a factor change, a bpp ask, a held
/// overuse or the entry into overuse.
fn logs_step(step: &CongestionStep, before: PathState) -> bool {
    step.changed
        || step.bpp_down
        || step.held
        || (step.state != before && step.state == PathState::Overuse)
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
            p.on_wire(19.7, pace_auto::frame_wire_bytes(1920, 1080, 8));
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
                p.on_wire(13.8, pace_auto::frame_wire_bytes(1920, 1080, 8));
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
            p.on_wire(19.7, pace_auto::frame_wire_bytes(1920, 1080, 8));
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

    /// vstack#121: a cut the congestion control holds for a REAL queue stays in force, but while a
    /// frame waits in the sender's own queue more than a frame interval the pace applies no factor
    /// and the frame spread drains the backlog; under a quarter interval the cut is back. Both
    /// bounds are strict.
    #[test]
    fn a_real_cut_is_lifted_only_while_the_sender_drains_its_own_backlog() {
        const TC: u64 = 17_617_300_000_000_000;
        const FRAME: u64 = 333_333;
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        for _ in 0..30 {
            p.on_wire(26.7, pace_auto::frame_wire_bytes(1920, 1080, 8));
        }
        let mut k = 0u64;
        // a frame taken after waiting `wait` (100 ns) in the sender's queue, sent 4 ms after its
        // timecode (the own delay the reports are judged against)
        let mut send = |p: &mut PaceControl, wait: i64| {
            let tc = TC + k * FRAME;
            k += 1;
            p.on_queue_wait(tc, wait);
            p.on_first_send(tc, tc as i64 + 40_000, 0);
            tc
        };
        let mut newest = 0;
        for _ in 0..60 {
            newest = send(&mut p, 0);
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
            Some((634, PaceSource::Congestion))
        );
        // a wait of exactly one interval is no backlog yet
        send(&mut p, 333_333);
        assert_eq!(p.changed(), None, "one interval: still the cut");
        send(&mut p, 333_334);
        assert_eq!(
            p.changed().map(|d| (d.mbps, d.source)),
            Some((721, PaceSource::FrameSpread)),
            "behind itself: the frame spread drains it"
        );
        assert_eq!(p.congestion.factor_pct(), 85, "the cut itself is kept");
        for wait in [1_300_000, 600_000, 90_000, 83_333] {
            send(&mut p, wait);
            assert_eq!(p.changed(), None, "{wait} behind: still draining");
        }
        send(&mut p, 83_332);
        assert_eq!(
            p.changed().map(|d| (d.mbps, d.source)),
            Some((634, PaceSource::Congestion)),
            "drained under a quarter interval: the cut is back"
        );
    }

    /// vstack#121 review round 3: the packet thread's one call takes a frame's queue wait BEFORE
    /// that frame's pace decision, so a frame behind its own sender already leaves at the frame
    /// spread; the status window reads the longest wait and the frames taken in the backlog, and
    /// starts over after each window.
    #[test]
    fn a_taken_frames_wait_moves_its_own_pace_decision_and_the_window_reads_it() {
        const TC: u64 = 17_617_300_000_000_000;
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        p.on_report_t(&report(1000));
        p.set_congestion_pct(50);
        assert_eq!(
            p.on_frame_taken(TC, 0).map(|d| (d.mbps, d.source)),
            Some((634, PaceSource::Congestion))
        );
        assert_eq!(
            p.on_frame_taken(TC + 333_333, 333_334)
                .map(|d| (d.mbps, d.source)),
            Some((721, PaceSource::FrameSpread)),
            "behind itself: this very frame leaves at the frame spread"
        );
        assert_eq!(
            p.on_frame_taken(TC + 666_666, 200_000),
            None,
            "still draining"
        );
        // the window's longest wait is the one a report's window held, by the frames' timecodes
        let mut w = crate::jxs_link::SendWindow::default();
        p.fill(&mut w);
        assert_eq!(
            (w.own_backlog_ms_max, w.own_backlogged),
            (Some(0.0), 2),
            "the window's one report (before these frames) held none of their waits"
        );
        p.on_report_t(&ReceiverReport {
            last_timecode_100ns: TC + 666_666,
            ..report(1000)
        });
        // a later report of the same window, 2 s on, holds none of these waits: the window keeps
        // the longest over its reports
        p.on_report_t(&ReceiverReport {
            last_timecode_100ns: TC + 666_666 + 20_000_001,
            ..report(1000)
        });
        p.set_congestion_pct(50);
        p.fill(&mut w);
        assert_eq!((w.own_backlog_ms_max, w.own_backlogged), (Some(33.3334), 0));
        assert_eq!(
            p.on_frame_taken(TC + 999_999, 83_332).map(|d| d.source),
            Some(PaceSource::Congestion),
            "drained: the cut is back"
        );
        // a report whose window ends before these frames holds none of their waits
        p.on_report_t(&ReceiverReport {
            last_timecode_100ns: TC - 1,
            ..report(1000)
        });
        let mut again = crate::jxs_link::SendWindow::default();
        p.fill(&mut again);
        assert_eq!(
            (again.own_backlog_ms_max, again.own_backlogged),
            (Some(0.0), 0),
            "a fresh window"
        );
    }

    /// vstack#121: the report's own-backlog window is its newest two seconds by timecode, the
    /// newest included and nothing newer; a wait of exactly one interval is no backlog, and the
    /// pace line's figure is the newest frame's wait (none = 0, never negative).
    #[test]
    fn the_own_backlog_window_and_the_newest_wait() {
        const TC: u64 = 17_617_300_000_000_000;
        let mut p = PaceControl::new(0, None);
        assert_eq!(p.newest_queue_wait_100ns(), 0, "no frame yet");
        let newest = TC + 100_000_000;
        p.on_queue_wait(newest - OWN_BACKLOG_WINDOW_100NS, 5_000_000);
        p.on_queue_wait(newest - OWN_BACKLOG_WINDOW_100NS + 1, 70);
        p.on_queue_wait(newest, 60);
        p.on_queue_wait(newest + 1, 4_000_000);
        assert_eq!(p.queue_wait_in_window_100ns(newest), 70);
        assert_eq!(p.queue_wait_in_window_100ns(newest + 1), 4_000_000);
        assert_eq!(p.queue_wait_in_window_100ns(TC), 0, "no frame in it");
        assert_eq!(p.newest_queue_wait_100ns(), 4_000_000);
        p.on_queue_wait(newest + 2, -5);
        assert_eq!(
            p.newest_queue_wait_100ns(),
            0,
            "a clock read back is no wait"
        );
        assert!(!p.own_backlog, "a negative wait leaves no backlog");
        // a whole window of frames is kept: the oldest of 60 still counts
        let mut p = PaceControl::new(0, None);
        for k in 0..60u64 {
            p.on_queue_wait(TC + k * 333_333, if k == 0 { 5_000_000 } else { 0 });
        }
        assert_eq!(p.queue_wait_in_window_100ns(TC + 59 * 333_333), 5_000_000);
    }

    /// vstack#121: a report holds a queue-only overuse only when a frame of its window waited MORE
    /// than one frame interval; at exactly one it cuts as before.
    #[test]
    fn a_report_holds_only_over_a_wait_of_more_than_one_interval() {
        const TC: u64 = 17_617_300_000_000_000;
        let run = |longest_wait: i64| {
            let mut p = PaceControl::new(0, None);
            p.set_own_link(Some(10_000));
            p.on_frames(1920, 1080, 8);
            let mut newest = 0;
            for k in 0..60u64 {
                newest = TC + k * 333_333;
                p.on_queue_wait(newest, if k == 50 { longest_wait } else { 0 });
                p.on_first_send(newest, newest as i64 + 40_000, 0);
            }
            let report = |seq, queue_us: i32| ReceiverReport {
                seq,
                camera_id: 100,
                frames: 30,
                link_mbps: 1000,
                last_timecode_100ns: newest,
                delay_mean_us: Some(1_000_000 + 4_400 + queue_us),
                ..ReceiverReport::default()
            };
            p.on_report(&report(0, 0), 1.0);
            p.on_report(&report(1, 0), 2.0);
            p.on_report(&report(2, 5_000), 3.0);
            (p.congestion.factor_pct(), p.take_bpp_down())
        };
        assert_eq!(run(333_333), (85, true), "one interval: cut");
        assert_eq!(run(333_334), (100, true), "more: held, the bpp still asked");
    }

    /// vstack#121: the packet thread's lateness is a paced frame's send span beyond its bytes' time
    /// at the pace in force, and the floor of a cut counts its MEAN over the last second, never
    /// below 0 as a whole (review round 3: keeping up depends on the mean time a frame takes, and a
    /// p50 hid a right-skewed lateness); a line-rate frame or one sent before any decision has none.
    #[test]
    fn the_lateness_is_the_send_span_beyond_the_bytes_at_the_pace() {
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        p.on_wire(40.0, pace_auto::frame_wire_bytes(1920, 1080, 8));
        assert!(p.lateness_us.is_empty(), "no decision in force yet");
        p.on_report_t(&report(1000));
        assert_eq!(p.changed().map(|d| d.mbps), Some(721));
        let bytes = pace_auto::frame_wire_bytes(1920, 1080, 8);
        let bytes_us = (bytes * 8 / 721) as f64;
        for extra_us in [1_000.0, 7_000.0, 1_000.0] {
            p.on_wire((bytes_us + extra_us) / 1000.0, bytes);
        }
        // the floor of a cut takes it at the next report: 704 Mb/s at 3 ms (`sender_need_mbps`)
        p.set_congestion_pct(50);
        assert_eq!(
            p.decision().mbps,
            634,
            "no report since: the plain frame's need"
        );
        p.on_report_t(&report(1000));
        p.set_congestion_pct(50);
        assert_eq!(
            p.decision().mbps,
            704,
            "the mean of 1, 7 and 1 ms is 3 ms (their p50 is 1 ms)"
        );
        let floor_of = |extra_us: &[f64]| {
            let mut c = PaceControl::new(0, None);
            c.set_own_link(Some(10_000));
            c.on_frames(1920, 1080, 8);
            c.on_report_t(&report(1000));
            c.changed();
            for e in extra_us {
                c.on_wire((bytes_us + e) / 1000.0, bytes);
            }
            c.on_report_t(&report(1000));
            c.set_congestion_pct(50);
            c.decision().mbps
        };
        assert_eq!(floor_of(&[-2_000.0]), 634, "early is no lateness");
        assert_eq!(
            floor_of(&[-1_000.0, 4_000.0]),
            pace_auto::sender_need_mbps(bytes, 30, 1_500) as u32,
            "an early frame counts in the mean: (4 - 1) / 2 ms"
        );
        let mut line = PaceControl::new(0, None);
        line.set_own_link(Some(1000));
        line.on_frames(1920, 1080, 8);
        line.on_report_t(&report(10_000));
        assert_eq!(line.changed().map(|d| d.mbps), Some(0));
        line.on_wire(40.0, pace_auto::frame_wire_bytes(1920, 1080, 8));
        assert!(
            line.lateness_us.is_empty(),
            "line rate has no pace to be late on"
        );
    }

    /// vstack#121 review round 3: the lateness reads against the wire bytes that left on the pace
    /// within the frame's span: a frame smaller than the pace's estimate is no less late, and a
    /// resend that left between its sends is no lateness.
    #[test]
    fn the_lateness_counts_the_bytes_that_left_on_the_pace() {
        let estimate = pace_auto::frame_wire_bytes(1920, 1080, 8);
        let cut_after = |bytes: u64, extra_us: f64| {
            let mut c = PaceControl::new(0, None);
            c.set_own_link(Some(10_000));
            c.on_frames(1920, 1080, 8);
            c.on_report_t(&report(1000));
            c.changed();
            let span_us = (bytes * 8 / 721) as f64 + extra_us;
            for _ in 0..SEND_SPANS {
                c.on_wire(span_us / 1000.0, bytes);
            }
            c.on_report_t(&report(1000));
            c.set_congestion_pct(50);
            c.decision().mbps
        };
        assert_eq!(
            cut_after(estimate * 95 / 100, 4_500.0),
            721,
            "a frame 5 % small, 4.5 ms late: no cut"
        );
        assert_eq!(
            cut_after(estimate + estimate / 20, 3_000.0),
            704,
            "a resend of 5 % between its sends: 3 ms late, not 4.3"
        );
        assert_eq!(
            cut_after(0, 40_000.0),
            721,
            "nothing paced in a 40 ms span: the floor is over the frame spread"
        );
    }

    /// vstack#121 review round 5: a frame later than one interval still cost the packet thread
    /// its time, so the floor counts it like any other. Left out as a stall (round 4), a spike
    /// just over one interval that recurs (36 ms on every 8th frame, 40 ms on every 10th) put the
    /// cut where the sender could not keep up, and its own backlog lifted the cut again: 184 and
    /// 150 congestion pace changes after 30 s in the bench, against 0. An occasional 100-130 ms
    /// stall gained nothing from leaving it out.
    #[test]
    fn a_frame_later_than_one_interval_still_costs_the_floor_its_time() {
        // 29 frames 3 ms late and a last one `last_us` late (exact: a 200 ms span and the bytes
        // that leave the rest of it at 721 Mb/s), then a report at a 50 % factor
        let with = |last_us: u64| {
            let mut c = PaceControl::new(0, None);
            c.set_own_link(Some(10_000));
            c.on_frames(1920, 1080, 8);
            c.on_report_t(&report(1000));
            assert_eq!(c.changed().map(|d| d.mbps), Some(721));
            for l in std::iter::repeat_n(3_000, 29).chain([last_us]) {
                c.on_wire(200.0, ((200_000 - l) * 721).div_ceil(8));
            }
            c.on_report_t(&report(1000));
            c.set_congestion_pct(50);
            (c.cut_lateness_us, c.decision().mbps)
        };
        assert_eq!(with(3_000), (3_000, 704));
        assert_eq!(with(17_000), (3_466, 716), "a skewed frame counts");
        assert_eq!(with(33_333), (4_011, 721), "one interval late counts");
        assert_eq!(with(33_334), (4_011, 721), "longer than one interval too");
        assert_eq!(with(40_000), (4_233, 721), "a 40 ms spike costs its time");
        assert_eq!(with(100_000), (6_233, 721), "a 100 ms stall too");
    }

    /// vstack#121 review round 5: a window in which the pace judged no report (the receiver gone,
    /// its reports off) knows no wait a report held, so the line reads `-` there, not 0.0, even
    /// with frames taken in the own backlog; a report whose window holds no wait reads 0.0.
    #[test]
    fn a_window_with_no_report_reads_no_backlog_figure() {
        const TC: u64 = 17_617_300_000_000_000;
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        p.on_frame_taken(TC, 400_000);
        let mut w = crate::jxs_link::SendWindow::default();
        p.fill(&mut w);
        let line = w.status_line();
        assert!(
            line.contains(" own_backlog_ms_max=- own_backlogged=1 "),
            "no report: {line}"
        );
        p.on_report_t(&ReceiverReport {
            last_timecode_100ns: TC - 1,
            ..report(1000)
        });
        p.fill(&mut w);
        let line = w.status_line();
        assert!(
            line.contains(" own_backlog_ms_max=0.0 own_backlogged=0 "),
            "a report, no wait in its window: {line}"
        );
        p.fill(&mut w);
        let line = w.status_line();
        assert!(
            line.contains(" own_backlog_ms_max=- own_backlogged=0 "),
            "the next window has no report again: {line}"
        );
        // a duplicated datagram is counted in `reports=` but the pace never judges it: still `-`
        let r = ReceiverReport {
            seq: 77,
            last_timecode_100ns: TC - 1,
            ..report(1000)
        };
        p.on_report(&r, 0.0);
        p.fill(&mut w);
        p.on_report(&r, 0.0);
        p.fill(&mut w);
        let line = w.status_line();
        assert!(
            line.contains(" own_backlog_ms_max=- own_backlogged=0 "),
            "a window with only a duplicate report: {line}"
        );
    }

    /// vstack#121 review round 4: the status window reads the mean lateness of its paced frames,
    /// unclamped (an early frame reads below 0), a frame over one interval too: what the
    /// floor counts. It starts over with each window; a line-rate window has none.
    #[test]
    fn the_window_reads_the_mean_lateness_of_its_paced_frames() {
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        p.on_report_t(&report(1000));
        assert_eq!(p.changed().map(|d| d.mbps), Some(721));
        // exact: a 200 ms span and the bytes that leave the rest of it at 721 Mb/s
        for l in [1_000i64, -2_000, 7_000, 50_000] {
            p.on_wire(200.0, ((200_000 - l) as u64 * 721).div_ceil(8));
        }
        let mut w = crate::jxs_link::SendWindow::default();
        p.fill(&mut w);
        assert_eq!(
            w.lateness_ms_avg,
            Some(14.0),
            "(1 - 2 + 7 + 50) / 4 ms, the frame over one interval in it"
        );
        p.on_wire(200.0, ((200_000 - 3_000) * 721u64).div_ceil(8));
        p.fill(&mut w);
        assert_eq!(w.lateness_ms_avg, Some(3.0), "a fresh window");
        p.fill(&mut w);
        assert_eq!(w.lateness_ms_avg, None, "no paced frame");
        let mut line = PaceControl::new(0, None);
        line.set_own_link(Some(1000));
        line.on_frames(1920, 1080, 8);
        line.on_report_t(&report(10_000));
        assert_eq!(line.changed().map(|d| d.mbps), Some(0));
        line.on_wire(20.0, 1);
        line.fill(&mut w);
        assert_eq!(w.lateness_ms_avg, None, "line rate");
    }

    /// vstack#121: a cut held at its floor keeps its pace through the packet thread's jitter: the
    /// floor takes a new lateness at a report, and only once it moved MORE than 0.5 ms.
    #[test]
    fn the_floor_of_a_cut_moves_only_on_a_lateness_step() {
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        p.on_frames(1920, 1080, 8);
        p.on_report_t(&report(1000));
        assert_eq!(p.changed().map(|d| d.mbps), Some(721));
        // a second of frames `us` late at the pace in force, then a report (the factor at 50 %)
        let late = |p: &mut PaceControl, us: f64| {
            let mbps = p.current.map_or(0, |d| d.mbps) as u64;
            let bytes_us = (pace_auto::frame_wire_bytes(1920, 1080, 8) * 8 / mbps) as f64;
            for _ in 0..SEND_SPANS {
                p.on_wire(
                    (bytes_us + us) / 1000.0,
                    pace_auto::frame_wire_bytes(1920, 1080, 8),
                );
            }
            p.on_report_t(&report(1000));
            p.set_congestion_pct(50);
            p.cut_lateness_us
        };
        assert_eq!(late(&mut p, 3_000.0), 3_000);
        assert_eq!(p.changed().map(|d| d.mbps), Some(704));
        for us in [3_200.0, 2_800.0, 3_500.0, 2_500.0] {
            assert_eq!(late(&mut p, us), 3_000, "{us} us: jitter");
            assert_eq!(p.changed(), None, "{us} us: the cut keeps its pace");
        }
        assert_eq!(late(&mut p, 3_501.0), 3_501, "a step");
        assert_eq!(p.changed().map(|d| d.mbps), Some(717));
        assert_eq!(late(&mut p, 3_001.0), 3_501, "exactly the step back: held");
        assert_eq!(late(&mut p, 3_000.0), 3_000, "past it: taken");
        assert_eq!(p.changed().map(|d| d.mbps), Some(704));
    }

    /// vstack#121: a judged report gets its log line on a factor change, a bpp ask, a held
    /// overuse, or the entry into overuse; a report that stays where it was does not.
    #[test]
    fn a_step_is_logged_when_it_changes_asks_holds_or_enters_overuse() {
        use crate::jxs_congestion::CongestionStep;
        let quiet = CongestionStep {
            state: PathState::Clean,
            ..CongestionStep::default()
        };
        assert!(!logs_step(&quiet, PathState::Clean));
        assert!(
            !logs_step(&quiet, PathState::Hold),
            "back to clean, no change"
        );
        for s in [
            CongestionStep {
                changed: true,
                ..quiet
            },
            CongestionStep {
                bpp_down: true,
                ..quiet
            },
            CongestionStep {
                held: true,
                ..quiet
            },
        ] {
            assert!(logs_step(&s, PathState::Clean), "{s:?}");
        }
        let over = CongestionStep {
            state: PathState::Overuse,
            ..CongestionStep::default()
        };
        assert!(logs_step(&over, PathState::Clean), "enters overuse");
        assert!(!logs_step(&over, PathState::Overuse), "stays in overuse");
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
        source: PaceSource,
    }

    /// The model's packet-thread lateness per frame (strih-snv: `wire_ms_avg` 29-30 at 721 Mb/s,
    /// where the bytes alone take 26.7 ms).
    const SIM_LATENESS_US: f64 = 3_000.0;

    /// vstack#121: the strih program sender (8 bpp, 10 GbE into stream's 1 GbE) on a CLEAN path,
    /// its host stalled once for `stall_us` at `stall_at_us`. Modelled as measured on strih-snv
    /// (21.12.2026): a frame's first slice is ready 4 ms after its timecode, its sends take its
    /// bytes at the pace plus [`SIM_LATENESS_US`], and a frame waits for the one before it (the
    /// wait the packet thread reports, `on_queue_wait`). The receiver reports once a second over
    /// the frames FINISHED in its second, by arrival, so a period holds fewer frames during a stall
    /// and more while the sender catches up; the sender judges each report with its own frames of
    /// the newest second by timecode. Reports reach the sender 1 ms after they are sent,
    /// `phase_us` into each second. Returns the frames and the bpp steps asked.
    fn run_host_stall(stall_at_us: f64, stall_us: f64, phase_us: f64) -> (Vec<SimFrame>, u32) {
        const TC: u64 = 17_617_300_000_000_000;
        const FRAME_US: f64 = 1_000_000.0 / 30.0;
        const READY_US: f64 = 4_000.0;
        const PATH_US: f64 = 400.0;
        const RX_AHEAD_US: f64 = 1_000_000.0;
        let mut p = PaceControl::new(0, None);
        p.set_own_link(Some(10_000));
        let bytes = pace_auto::frame_wire_bytes(1920, 1080, 8) as f64;
        let mut frames: Vec<SimFrame> = Vec::new();
        let mut asks = 0u32;
        let mut pace = PaceDecision::default();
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
                asks += p.take_bpp_down() as u32;
                next_report += 1;
            }
            let tc = TC + k * 333_333;
            p.on_frames(1920, 1080, 8);
            p.on_queue_wait(tc, ((start - ready) * 10.0) as i64);
            if let Some(d) = p.changed() {
                pace = d;
            }
            let wire = bytes * 8.0 / pace.mbps as f64 + SIM_LATENESS_US;
            p.on_wire(wire / 1000.0, bytes as u64);
            p.on_first_send(tc, TC as i64 + (start * 10.0) as i64, 0);
            frames.push(SimFrame {
                tc,
                ready_us: ready,
                start_us: start,
                wire_us: wire,
                pace_mbps: pace.mbps,
                source: pace.source,
            });
            end_prev = start + wire;
        }
        (frames, asks)
    }

    /// vstack#121 (strih-snv 21.12.2026, v1.9.20): one ~130 ms stall of the sender's own host on a
    /// clean path. The frames it held back leave back to back, so the receiver's second holds
    /// other frames than the sender's own second: their means differ by a share of the backlog,
    /// over the 4 ms queue bound, and the congestion control read "overuse". It cut the pace to
    /// the frame's need (634 Mb/s at 8 bpp), where the packet thread's own lateness leaves no
    /// slack, so the backlog the stall left never drained (15-30 s of a full queue live, 2 frames
    /// dropped behind the pool). The owner (camera-box#1637, 21.12.2026) keeps the bpp steps: a
    /// step may come, but the pace must keep the frame spread while the sender drains its own
    /// backlog, the phantom never cuts the factor, and the queue is gone as fast as the frame
    /// spread's slack allows: within ~2 s of a 130 ms stall. Review round 2: stalls up to the
    /// program link's pool (8 frames, 267 ms), at several points of the report second.
    #[test]
    fn a_host_stall_on_a_clean_path_drains_its_backlog_at_the_frame_spread() {
        const FRAME_US: f64 = 1_000_000.0 / 30.0;
        let spread_wire =
            pace_auto::frame_wire_bytes(1920, 1080, 8) as f64 * 8.0 / 721.0 + SIM_LATENESS_US;
        let slack = FRAME_US - spread_wire;
        let mut asks = 0;
        for stall in [130_000.0, 200_000.0, 250_000.0] {
            // 173.7 ms: a 200 ms stall 473.7 ms into a report's second reads its phantom with no
            // wait over an interval in the newest 0.2 s (`OWN_BACKLOG_WINDOW_100NS`)
            for offset in [0.0, 110_000.0, 173_662.0, 370_000.0, 610_000.0] {
                let stall_at = 10_300_000.0 + offset;
                for phase in [0.0, 250_000.0, 500_000.0, 750_000.0] {
                    let at = format!("stall {stall} at {stall_at}, reports at {phase}");
                    let (frames, a) = run_host_stall(stall_at, stall, phase);
                    asks += a;
                    let wait = |f: &SimFrame| f.start_us - f.ready_us;
                    assert!(
                        frames
                            .iter()
                            .filter(|f| (5_000_000.0..stall_at).contains(&f.start_us))
                            .all(|f| wait(f) < 1.0 && f.pace_mbps == 721),
                        "{at}: the quiet sender keeps up at the frame spread"
                    );
                    let worst = frames.iter().map(wait).fold(0.0, f64::max);
                    assert!(worst >= stall - FRAME_US, "{at}: the stall queues frames");
                    for f in frames.iter().filter(|f| f.start_us >= stall_at) {
                        assert_ne!(
                            f.source,
                            PaceSource::Congestion,
                            "{at}: the stall's phantom queue cut the pace factor"
                        );
                        assert!(
                            wait(f) < 1.0 || f.pace_mbps >= 721,
                            "{at}: a frame {:.1} ms behind ran at {} Mb/s, under the frame \
                             spread",
                            wait(f) / 1000.0,
                            f.pace_mbps
                        );
                    }
                    // the frame spread's slack drains it, a frame's worth of margin
                    let drained = stall_at + stall + (worst / slack + 1.0) * FRAME_US;
                    let late = frames
                        .iter()
                        .filter(|f| f.start_us >= drained)
                        .map(wait)
                        .fold(0.0, f64::max);
                    assert!(
                        late < 1.0,
                        "{at}: the queue is gone {:.2} s after the stall, still {:.1} ms behind",
                        (drained - stall_at - stall) / 1e6,
                        late / 1000.0
                    );
                    if stall <= 130_000.0 {
                        assert!(drained - stall_at - stall < 2_000_000.0, "{at}");
                    }
                }
            }
        }
        assert!(
            asks > 0,
            "the phantom still asks the auto bpp (owner 21.12.2026)"
        );
    }
}
