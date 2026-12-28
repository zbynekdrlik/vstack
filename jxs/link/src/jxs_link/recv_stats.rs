//! Issue 1387: the receive probe's per-window statistics (pure; buffers reused per window).

/// Sorted-sample percentile (nearest rank). `None` for no samples.
pub fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    Some(sorted[rank.clamp(1, sorted.len()) - 1])
}

/// One window of a receiver's hold (vstack#38): the change of its [`super::HoldCounts`] and the
/// requests it sent.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HoldWindow {
    /// Datagrams and whole slices asked for the first time: the raw loss FEC did not repair.
    pub asked_datagrams: u64,
    pub asked_slices: u64,
    pub repeated: u64,
    pub recovered: u64,
    pub too_late: u64,
    pub requests_sent: u64,
}

impl HoldWindow {
    /// The window from the counts at its start to those at its end.
    pub fn between(start: super::HoldCounts, end: super::HoldCounts, requests_sent: u64) -> Self {
        Self {
            asked_datagrams: end.asked_datagrams - start.asked_datagrams,
            asked_slices: end.asked_slices - start.asked_slices,
            repeated: end.repeated - start.repeated,
            recovered: end.recovered - start.recovered,
            too_late: end.too_late - start.too_late,
            requests_sent,
        }
    }
}

/// One receive window (the probe prints one line per window and resets it).
#[derive(Debug, Default)]
pub struct RecvWindow {
    pub frames: u64,
    pub concealed_frames: u64,
    pub lost_slices: u64,
    pub undecodable_frames: u64,
    pub datagrams: u64,
    pub bytes: u64,
    pub duplicate: u64,
    pub stale: u64,
    pub malformed: u64,
    pub resyncs: u64,
    /// Datagrams of another camera id than the one taken.
    pub foreign: u64,
    /// Receiver reports sent back to the sender (the automatic bpp's back channel).
    pub reports_sent: u64,
    /// Datagrams the FEC rebuilt (issue 1387 item 3), FEC datagrams that were not valid.
    pub fec_repaired: u64,
    pub fec_malformed: u64,
    /// vstack#47: datagrams from another source than the declared sender, dropped unread.
    pub foreign_sender: u64,
    /// vstack#58: datagrams longer than 1472 (the sender runs jumbo: all but a slice's short last
    /// one), and the sender's jumbo probes this receiver answered.
    pub jumbo_dgrams: u64,
    pub probes: u64,
    /// vstack#38: the most datagrams one frame missed from its own sending (after FEC; held
    /// or not: [`super::FrameReport::missing_dgrams`]).
    pub max_missing_dgrams: u32,
    /// vstack#38: frames of which no datagram came (a whole frame lost, or skipped by the sender).
    pub frames_skipped: u64,
    /// vstack#185: which of those the sender left out and which were lost on the way, and its camera's
    /// signal (`None` = the sender does not say it). The word on a frame skipped at the window's end
    /// may come in the next one.
    pub sender: Option<super::SenderSays>,
    /// vstack#38: what the hold did in the window (`None` = no hold on this receiver).
    pub hold: Option<HoldWindow>,
    /// Sender timecode -> frame decoded here, ms (both on the dantesync wall clock).
    latency_ms: Vec<f64>,
    /// Sender timecode -> first datagram on the wire here, ms.
    first_arrival_ms: Vec<f64>,
    /// First -> last datagram of a frame, ms (the wire-side arrival spread).
    spread_ms: Vec<f64>,
}

impl RecvWindow {
    pub fn note_frame(
        &mut self,
        latency_ms: f64,
        first_arrival_ms: f64,
        spread_ms: f64,
        lost: u32,
    ) {
        self.frames += 1;
        self.lost_slices += lost as u64;
        if lost > 0 {
            self.concealed_frames += 1;
        }
        self.latency_ms.push(latency_ms);
        self.first_arrival_ms.push(first_arrival_ms);
        self.spread_ms.push(spread_ms);
    }

    /// Clear for the next window, keeping the sample buffers' capacity.
    pub fn reset(&mut self) {
        let (mut a, mut b, mut c) = (
            std::mem::take(&mut self.latency_ms),
            std::mem::take(&mut self.first_arrival_ms),
            std::mem::take(&mut self.spread_ms),
        );
        a.clear();
        b.clear();
        c.clear();
        *self = Self {
            latency_ms: a,
            first_arrival_ms: b,
            spread_ms: c,
            ..Self::default()
        };
    }

    /// `jxs recv: fps= frames= concealed= lost_slices= ... (issue 1387)` for a window of
    /// `window_s` seconds. Sorts the sample buffers in place.
    pub fn status_line(&mut self, window_s: f64) -> String {
        let fmt = |v: Option<f64>| v.map_or("na".to_string(), |x| format!("{x:.2}"));
        let cmp = |a: &f64, b: &f64| a.total_cmp(b);
        self.latency_ms.sort_by(cmp);
        self.first_arrival_ms.sort_by(cmp);
        self.spread_ms.sort_by(cmp);
        let fps = if window_s > 0.0 {
            self.frames as f64 / window_s
        } else {
            0.0
        };
        let mbps = if window_s > 0.0 {
            self.bytes as f64 * 8.0 / window_s / 1e6
        } else {
            0.0
        };
        format!(
            "jxs recv: fps={fps:.2} frames={} concealed={} lost_slices={} undecodable={} datagrams={} mbps={mbps:.1} \
             latency_ms_p50/p99/max={}/{}/{} first_arrival_ms_p50/max={}/{} spread_ms_p50/max={}/{} \
             dup={} stale={} malformed={} resyncs={} foreign={} reports={} fec_repaired={} fec_malformed={} \
             max_missing_dgrams={} frames_skipped={} {} foreign_sender={} jumbo_dgrams={} probes={} {} (issue 1387)",
            self.frames,
            self.concealed_frames,
            self.lost_slices,
            self.undecodable_frames,
            self.datagrams,
            fmt(percentile(&self.latency_ms, 50.0)),
            fmt(percentile(&self.latency_ms, 99.0)),
            fmt(self.latency_ms.last().copied()),
            fmt(percentile(&self.first_arrival_ms, 50.0)),
            fmt(self.first_arrival_ms.last().copied()),
            fmt(percentile(&self.spread_ms, 50.0)),
            fmt(self.spread_ms.last().copied()),
            self.duplicate,
            self.stale,
            self.malformed,
            self.resyncs,
            self.foreign,
            self.reports_sent,
            self.fec_repaired,
            self.fec_malformed,
            self.max_missing_dgrams,
            self.frames_skipped,
            match self.hold {
                Some(h) => format!(
                    "asked_dgrams={} asked_slices={} asked_again={} recovered={} too_late={} requests_sent={}",
                    h.asked_datagrams,
                    h.asked_slices,
                    h.repeated,
                    h.recovered,
                    h.too_late,
                    h.requests_sent
                ),
                None => "asked_dgrams=- asked_slices=- asked_again=- recovered=- too_late=- requests_sent=-"
                    .to_string(),
            },
            self.foreign_sender,
            self.jumbo_dgrams,
            self.probes,
            match self.sender {
                Some(s) => format!(
                    "left_out={} lost_whole={} signal={}",
                    s.left_out,
                    s.lost,
                    match s.signal {
                        Some(true) => "yes",
                        Some(false) => "no",
                        None => "-",
                    }
                ),
                None => "left_out=- lost_whole=- signal=-".to_string(),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_window_is_the_change_of_its_counts() {
        let c = |k: u64| super::super::HoldCounts {
            asked_datagrams: 10 * k,
            asked_slices: 3 * k,
            repeated: 2 * k,
            recovered: 9 * k,
            too_late: k,
        };
        assert_eq!(
            HoldWindow::between(c(2), c(5), 7),
            HoldWindow {
                asked_datagrams: 30,
                asked_slices: 9,
                repeated: 6,
                recovered: 27,
                too_late: 3,
                requests_sent: 7,
            }
        );
    }

    #[test]
    fn nearest_rank_percentiles() {
        let v: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(&v, 50.0), Some(50.0));
        assert_eq!(percentile(&v, 99.0), Some(99.0));
        assert_eq!(percentile(&v, 100.0), Some(100.0));
        assert_eq!(percentile(&[7.0], 1.0), Some(7.0));
        assert_eq!(percentile(&[], 50.0), None);
    }

    #[test]
    fn the_status_line_reports_the_window_and_reset_keeps_capacity() {
        let mut w = RecvWindow::default();
        for i in 0..60 {
            w.note_frame(15.0 + i as f64 * 0.01, 1.0, 0.5, if i == 3 { 2 } else { 0 });
        }
        w.bytes = 60 * 1_000_000;
        w.datagrams = 60 * 700;
        let line = w.status_line(1.0);
        assert!(
            line.starts_with("jxs recv: fps=60.00 frames=60 concealed=1 lost_slices=2 "),
            "{line}"
        );
        assert!(line.contains("mbps=480.0"), "{line}");
        assert!(
            line.contains("latency_ms_p50/p99/max=15.29/15.59/15.59"),
            "{line}"
        );
        assert!(
            line.ends_with(
                " reports=0 fec_repaired=0 fec_malformed=0 max_missing_dgrams=0 frames_skipped=0 asked_dgrams=- asked_slices=- asked_again=- recovered=- too_late=- requests_sent=- foreign_sender=0 jumbo_dgrams=0 probes=0 left_out=- lost_whole=- signal=- (issue 1387)"
            ),
            "{line}"
        );
        // vstack#185: what the sender says of the frames that did not come
        for (signal, word) in [(Some(true), "yes"), (Some(false), "no"), (None, "-")] {
            w.sender = Some(super::super::SenderSays {
                left_out: 3,
                lost: 2,
                signal,
            });
            let line = w.status_line(1.0);
            assert!(
                line.ends_with(&format!(
                    " probes=0 left_out=3 lost_whole=2 signal={word} (issue 1387)"
                )),
                "{line}"
            );
        }
        let cap = w.latency_ms.capacity();
        w.reset();
        assert_eq!(w.frames, 0);
        assert_eq!(w.latency_ms.capacity(), cap);
        assert!(w
            .status_line(1.0)
            .contains("latency_ms_p50/p99/max=na/na/na"));
    }
}
