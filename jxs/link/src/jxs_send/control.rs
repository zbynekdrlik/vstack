//! Issue 1387: the packet thread's control of the link (the auto bpp's side on `jxs-send`; the
//! parent module doc). Built only with the `jxs` feature.

use super::{jxs_link, BppMode, PaceControl, SenderOptions, Stats};
use crate::jxs_auto_bpp::{AutoBpp, AutoBppConfig, Decision, Second};
use crate::jxs_link::SendWindow;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The packet thread's side of the bpp (issue 1387 auto bpp): which bpp the frames on the wire
/// carry, the one-second observations, the receiver reports, and (in [`BppMode::Auto`]) the
/// controller whose decisions the feeder applies through `want`.
pub(super) struct BppControl {
    ctl: Option<AutoBpp>,
    want: Arc<AtomicU32>,
    /// The bpp of the session whose frames are being sent.
    session_bpp: u32,
    /// A new session arrived: its first frame tells the controller where it starts.
    apply_pending: bool,
    origin: Instant,
    last_tick: Instant,
    sec_encode_ms: Vec<f64>,
    /// vstack#97: the codec time of every frame since the last status line.
    window_codec_ms: f64,
    sec_errors: u64,
    last_report_at: Option<Instant>,
    /// Receiver reports read since the last status line.
    reports: u64,
    /// Datagrams the receiver's reports say its FEC rebuilt, since the last status line.
    fec_repaired: u64,
    /// vstack#98: the slices the receiver's reports say it lost since the last status line, and
    /// its newest bpp cap (0 = none).
    rx_slices_lost: u64,
    rx_bpp_cap: u32,
    /// vstack#112: the frames the reports say it decoded late, since the last status line.
    rx_late_frames: u64,
    /// The automatic pace (issue 1387): fed the receiver's link from every report.
    pub(super) pace: PaceControl,
}

impl BppControl {
    pub(super) fn new(
        opts: SenderOptions,
        want: Arc<AtomicU32>,
        own_iface: Option<String>,
    ) -> Self {
        let mode = opts.bpp;
        let ctl = match mode {
            BppMode::Fixed(_) => None,
            BppMode::Auto { min, max } => Some(AutoBpp::new(
                opts.auto_config
                    .unwrap_or_else(|| AutoBppConfig::new(min, max)),
            )),
        };
        let now = Instant::now();
        Self {
            ctl,
            session_bpp: mode.start(),
            want,
            apply_pending: true,
            origin: now,
            last_tick: now,
            sec_encode_ms: Vec::with_capacity(64),
            sec_errors: 0,
            last_report_at: None,
            reports: 0,
            fec_repaired: 0,
            rx_slices_lost: 0,
            rx_bpp_cap: 0,
            rx_late_frames: 0,
            window_codec_ms: 0.0,
            pace: PaceControl::new(opts.pace_mbps, own_iface),
        }
    }

    /// The bpp of the session whose frames are being sent.
    pub(super) fn session_bpp(&self) -> u32 {
        self.session_bpp
    }

    pub(super) fn on_session(&mut self, bpp: u32) {
        self.session_bpp = bpp;
        self.apply_pending = true;
        // the old session's frames say nothing about this level (vstack#97)
        self.sec_encode_ms.clear();
    }

    /// The first frame of a session is about to be sent.
    pub(super) fn on_frame(&mut self, timecode_100ns: i64) {
        if std::mem::take(&mut self.apply_pending) {
            if let Some(c) = self.ctl.as_mut() {
                c.applied(self.session_bpp, timecode_100ns.max(0) as u64);
            }
        }
    }

    pub(super) fn on_frame_sent(&mut self, encode_ms: f64) {
        self.sec_encode_ms.push(encode_ms);
        self.window_codec_ms += encode_ms;
    }

    pub(super) fn on_frame_error(&mut self) {
        self.sec_errors += 1;
    }

    pub(super) fn on_refused(&mut self, bpp: u32, penalize: bool) {
        let Some(c) = self.ctl.as_mut() else { return };
        // only a step the controller waits on is answered (a geometry refusal at the bpp it
        // already runs is the feeder's own ERROR line, nothing to do here)
        if c.target() != bpp || c.current() == bpp {
            return;
        }
        if penalize {
            c.refused(bpp);
        } else {
            c.cancelled(bpp);
        }
        self.want.store(c.target(), Ordering::Relaxed);
        tracing::warn!(
            "jxs send: no session at {bpp} bpp -- staying at {} (issue 1387)",
            c.current()
        );
    }

    /// Every loop turn, with the receiver's report just read (if any): once a second, tick the
    /// controller.
    pub(super) fn poll_report(&mut self, report: Option<jxs_link::ReceiverReport>, stats: &Stats) {
        if let Some(r) = report {
            let now = Instant::now();
            self.last_report_at = Some(now);
            self.reports += 1;
            self.fec_repaired += r.fec_repaired as u64;
            self.rx_slices_lost += r.lost_slices as u64;
            self.rx_late_frames += r.late_frames as u64;
            self.rx_bpp_cap = r.max_bpp;
            let now_s = now.duration_since(self.origin).as_secs_f64();
            self.pace.on_report(&r, now_s);
            if let Some(c) = self.ctl.as_mut() {
                c.note_report(r, now_s);
            }
        }
        if self.last_tick.elapsed() < Duration::from_millis(jxs_link::REPORT_PERIOD_MS) {
            return;
        }
        let now = Instant::now();
        let second_ms = now.duration_since(self.last_tick).as_secs_f64() * 1000.0;
        self.last_tick = now;
        self.pace.refresh_own_link();
        let dropped = stats.dropped_tick.swap(0, Ordering::Relaxed);
        let (_, p99, _) = crate::jxs_bench::p50_p99_max(&mut self.sec_encode_ms);
        let second = Second {
            frames: self.sec_encode_ms.len() as u32,
            encode_load: self.sec_encode_ms.iter().sum::<f64>() / second_ms,
            dropped_busy: dropped,
            encode_errors: std::mem::take(&mut self.sec_errors),
            congested: self.pace.take_bpp_down(),
        };
        self.sec_encode_ms.clear();
        let Some(c) = self.ctl.as_mut() else { return };
        let now_s = self.origin.elapsed().as_secs_f64();
        if let Decision::Step { from, to, reason } = c.tick(&second, now_s) {
            self.want.store(to, Ordering::Relaxed);
            tracing::info!(
                "jxs send: bpp {from} -> {to} ({reason}; second: frames={} encode_load={:.2} encode_p99_ms={:.2} dropped_busy={} encode_errors={} congested={}) (issue 1387)",
                second.frames,
                second.encode_load,
                p99,
                second.dropped_busy,
                second.encode_errors,
                second.congested
            );
        }
    }

    /// The status line's bpp fields (and the window's report count, restarted).
    pub(super) fn fill(&mut self, w: &mut SendWindow) {
        w.reports = std::mem::take(&mut self.reports);
        w.fec_repaired = std::mem::take(&mut self.fec_repaired);
        w.rx_slices_lost = std::mem::take(&mut self.rx_slices_lost);
        w.rx_late_frames = std::mem::take(&mut self.rx_late_frames);
        w.codec_ms_sum = std::mem::take(&mut self.window_codec_ms);
        // a window with no report knows no cap: the newest one may be long gone
        w.rx_bpp_cap = if w.reports > 0 { self.rx_bpp_cap } else { 0 };
        w.bpp = self.session_bpp;
        w.auto = self.ctl.is_some();
        w.bpp_reason = self.ctl.as_ref().and_then(|c| c.last_reason());
        w.report_age_s = self.last_report_at.map(|t| t.elapsed().as_secs_f64());
        self.pace.fill(w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jxs_send::BppMode;

    fn report(lost_slices: u32, max_bpp: u32) -> jxs_link::ReceiverReport {
        jxs_link::ReceiverReport {
            lost_slices,
            max_bpp,
            ..Default::default()
        }
    }

    /// vstack#98: a window carries the loss its receiver reports and the receiver's newest cap;
    /// the loss restarts with each window, the cap stays until a report changes it.
    #[test]
    fn a_window_carries_the_reported_loss_and_the_receivers_cap() {
        let mut c = BppControl::new(
            SenderOptions::new(BppMode::Fixed(6), None),
            Arc::new(AtomicU32::new(6)),
            None,
        );
        let stats = Stats::default();
        c.poll_report(Some(report(2, 4)), &stats);
        c.poll_report(Some(report(5, 4)), &stats);
        let mut w = SendWindow::default();
        c.fill(&mut w);
        assert_eq!((w.rx_slices_lost, w.rx_bpp_cap, w.reports), (7, 4, 2));
        c.poll_report(Some(report(0, 0)), &stats);
        let mut w = SendWindow::default();
        c.fill(&mut w);
        assert_eq!((w.rx_slices_lost, w.rx_bpp_cap), (0, 0), "the cap lifted");
        c.poll_report(Some(report(1, 5)), &stats);
        let mut w = SendWindow::default();
        c.fill(&mut w);
        assert_eq!((w.rx_slices_lost, w.rx_bpp_cap), (1, 5));
        // a window with no report knows neither: no cap carried over from an old report
        c.poll_report(None, &stats);
        let mut w = SendWindow::default();
        c.fill(&mut w);
        assert_eq!((w.rx_slices_lost, w.rx_bpp_cap, w.reports), (0, 0, 0));
    }

    /// vstack#112: a frame the receiver decoded late was not shown in time, though no slice of it
    /// was lost. The window counts it, and only the window it was reported in.
    #[test]
    fn a_window_carries_the_frames_the_receiver_reported_late() {
        let mut c = BppControl::new(
            SenderOptions::new(BppMode::Fixed(6), None),
            Arc::new(AtomicU32::new(6)),
            None,
        );
        let stats = Stats::default();
        for late_frames in [2, 1] {
            let r = jxs_link::ReceiverReport {
                late_frames,
                ..Default::default()
            };
            c.poll_report(Some(r), &stats);
        }
        let mut w = SendWindow::default();
        c.fill(&mut w);
        assert_eq!(w.rx_late_frames, 3);
        c.poll_report(Some(report(0, 0)), &stats);
        let mut w = SendWindow::default();
        c.fill(&mut w);
        assert_eq!(w.rx_late_frames, 0);
    }

    const TC0: i64 = 17_977_646_000_000_000;

    /// The automatic bpp, climbing after one clean second, with its first frame sent at 4 bpp.
    fn auto() -> (BppControl, Stats) {
        let mut cfg = AutoBppConfig::new(4, 8);
        cfg.up_after_s = 1;
        let mode = BppMode::Auto { min: 4, max: 8 };
        let opts = SenderOptions {
            auto_config: Some(cfg),
            ..SenderOptions::new(mode, None)
        };
        let mut c = BppControl::new(opts, Arc::new(AtomicU32::new(4)), None);
        c.on_frame(TC0);
        (c, Stats::default())
    }

    /// One second in which the encoder took `encode_ms` for its frames and the receiver reported
    /// nothing lost or late (report `seq`). Returns the bpp the controller wants after it; a step
    /// is applied, as the feeder does.
    fn second(c: &mut BppControl, stats: &Stats, seq: u32, encode_ms: &[f64]) -> u32 {
        seconds(c, stats, seq, encode_ms, 1)
    }

    /// The same with the tick `late`: that many seconds after the last one.
    fn seconds(c: &mut BppControl, stats: &Stats, seq: u32, encode_ms: &[f64], late: u64) -> u32 {
        for ms in encode_ms {
            c.on_frame_sent(*ms);
        }
        c.last_tick = Instant::now() - Duration::from_secs(late);
        let tc = TC0 + (seq as i64 + 1) * 10_000_000;
        let r = jxs_link::ReceiverReport {
            seq,
            frames: 30,
            last_timecode_100ns: tc as u64,
            ..Default::default()
        };
        c.poll_report(Some(r), stats);
        let want = c.want.load(Ordering::Relaxed);
        if want != c.session_bpp() {
            c.on_session(want);
            c.on_frame(tc + 1);
        }
        want
    }

    /// `slow` frames of `slow_ms` in a second of 30, the others at the 15.5 ms a hot camera
    /// takes at 8 bpp.
    fn with_slow(slow: usize, slow_ms: f64) -> Vec<f64> {
        let mut v = vec![15.5; 30 - slow];
        v.extend(vec![slow_ms; slow]);
        v
    }

    /// vstack#97: PP cam7 on 20.12.2026 went from 8 to 4 bpp on air, each step from one to four
    /// frames of 30-38 ms in a second whose other frames took 15 ms. Nothing was dropped, lost or
    /// late: an encoder at half load catches such a frame up at once.
    #[test]
    fn a_few_slow_frames_in_a_second_keep_the_quality() {
        for slow in 1..=4 {
            let (mut c, stats) = auto();
            assert_eq!(second(&mut c, &stats, 0, &[15.5; 30]), 5);
            assert!(
                second(&mut c, &stats, 1, &with_slow(slow, 38.2)) >= 5,
                "{slow} slow frames lowered the quality"
            );
        }
    }

    /// vstack#97: and they do not stop the climb back either.
    #[test]
    fn a_slow_frame_in_every_second_does_not_stop_the_climb() {
        let (mut c, stats) = auto();
        let got: Vec<u32> = (0..5)
            .map(|seq| second(&mut c, &stats, seq, &with_slow(1, 38.2)))
            .collect();
        assert_eq!(got, [5, 6, 7, 8, 8]);
    }

    /// vstack#97: an encoder busy for more than three quarters of the second has no room left to
    /// catch a delay up. It steps down before the first dropped frame.
    #[test]
    fn an_encoder_near_its_limit_steps_down() {
        let (mut c, stats) = auto();
        assert_eq!(second(&mut c, &stats, 0, &[15.5; 30]), 5);
        assert_eq!(second(&mut c, &stats, 1, &[24.0; 30]), 5, "72 % busy: stay");
        // 90 %, not just over the limit: a test thread held back for 40 ms makes the second longer
        assert_eq!(second(&mut c, &stats, 2, &[30.0; 30]), 4, "90 % busy");
    }

    /// vstack#97: the load is the share of the second the encoder worked, so a second with few
    /// frames is not a busy one, however long one of them took.
    #[test]
    fn a_slow_frame_in_a_nearly_empty_second_is_no_load() {
        let (mut c, stats) = auto();
        assert_eq!(second(&mut c, &stats, 0, &[15.5; 30]), 5);
        assert!(second(&mut c, &stats, 1, &[60.0]) >= 5);
    }

    /// vstack#97: the status line shows the load in every window, not only at a step: the codec
    /// time of all its frames, each window its own.
    #[test]
    fn a_window_carries_the_codec_time_of_its_frames() {
        let (mut c, stats) = auto();
        second(&mut c, &stats, 0, &[15.5; 30]);
        second(&mut c, &stats, 1, &[20.0; 30]);
        let mut w = SendWindow::default();
        c.fill(&mut w);
        assert!((w.codec_ms_sum - 1065.0).abs() < 1e-6, "{}", w.codec_ms_sum);
        c.fill(&mut w);
        assert_eq!(w.codec_ms_sum, 0.0);
    }

    /// A tick that comes late covers more frames and more time: the load is the same.
    #[test]
    fn a_late_tick_reads_the_load_over_its_own_time() {
        let (mut c, stats) = auto();
        assert_eq!(seconds(&mut c, &stats, 0, &[15.5; 60], 2), 5);
    }

    /// Review of vstack#97: the frames of the level just left say nothing about the new one. A
    /// second that began with them must not cost a second step.
    #[test]
    fn the_frames_before_a_step_do_not_count_after_it() {
        let (mut c, stats) = auto();
        second(&mut c, &stats, 0, &[15.5; 30]);
        assert_eq!(second(&mut c, &stats, 1, &[15.5; 30]), 6);
        assert_eq!(second(&mut c, &stats, 2, &[40.0; 24]), 5, "96 % busy");
        // twenty frames of the old session were still on their way when it was swapped
        for _ in 0..20 {
            c.on_frame_sent(40.0);
        }
        c.on_session(5);
        c.on_frame(TC0 + 50_000_000);
        assert!(second(&mut c, &stats, 4, &[15.5; 10]) >= 5);
    }
}
