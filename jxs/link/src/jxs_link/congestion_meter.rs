//! Issue 1387 (owner 29.10.2026: "nech aj nieco znesie a vie sa obnovit"): the RECEIVER's half of
//! the early congestion signal, pure. Fed every finished frame, drained once per report period
//! into the version-2 report fields the sender's controller (`crate::jxs_congestion`) reads BEFORE
//! any loss:
//!
//! - **The delay mean.** Per frame `d` = the first datagram's arrival (receiver clock) minus the
//!   frame's genlock timecode (sender clock); the period's MEAN in microseconds (a mean, so a set one
//!   frame off the sender's moves it by a fraction of a slot, never a whole one: review round 2). `d` holds the
//!   sender's own delay before its first send (on a cambox the capture's PHASE in its emit slot,
//!   0..16.7 ms and drifting, plus the encode), the path delay, and the two clocks' offset. Only the
//!   SENDER knows its own part, so the sender subtracts it and keeps the "no queue" base
//!   (`crate::jxs_congestion::PathDelay`); the receiver only measures.
//! - **The delay spread.** p90 - p10 of the same `d`, DIAGNOSTIC only (no decision reads it since
//!   review round 2; it stays on the wire, the version-2 layout is frozen).
//! - **The arrival span.** The p50 of last-minus-first arrival over the period's WHOLE frames (no
//!   lost slice): a bottleneck that delivers slower than the sender sends stretches it.
//!
//! A period with no frame reports none of them.
//!
//! **Wall steps never read as delay.** dantesync STEPS a box's wall clock now and then (a
//! correction, the nightly date step). Both ends measure on the wall clock minus its own steps
//! ([`WallSteps`]: `CLOCK_REALTIME - CLOCK_MONOTONIC` moves only on a step, both share every rate
//! adjustment), so a step on the receiver leaves the arrival times continuous, and a step on the
//! sender shifts its timecodes and its own first-send delay alike (cancelled by the subtraction).

#[cfg(target_os = "linux")] // libc clocks; the senders and receivers that read it are Linux only
/// The wall clock's steps since this was made (module doc), 100 ns.
#[derive(Debug, Clone, Copy)]
pub struct WallSteps {
    offset0: i64,
}

#[cfg(target_os = "linux")]
/// Two monotonic reads further apart than this bracket a preemption: read again.
const BRACKET_MAX_100NS: i64 = 500;

#[cfg(target_os = "linux")]
fn realtime_minus_monotonic_100ns() -> i64 {
    let read = |id| {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `t` is a valid out-pointer; both clock ids exist on every Linux.
        unsafe { libc::clock_gettime(id, &mut t) };
        t.tv_sec * 10_000_000 + t.tv_nsec / 100
    };
    // REALTIME bracketed by two MONOTONIC reads, against their midpoint: a thread preempted
    // between two plain reads would read a "step" as long as the preemption (review round 4: the
    // sender's step epoch moves on 1 ms). A few tries, then the tightest bracket seen.
    let mut best: Option<(i64, i64)> = None;
    for _ in 0..4 {
        let m0 = read(libc::CLOCK_MONOTONIC);
        let r = read(libc::CLOCK_REALTIME);
        let m1 = read(libc::CLOCK_MONOTONIC);
        let width = m1 - m0;
        let value = r - (m0 + width / 2);
        if best.is_none_or(|(w, _)| width < w) {
            best = Some((width, value));
        }
        if width <= BRACKET_MAX_100NS {
            break;
        }
    }
    best.map_or(0, |(_, v)| v)
}

#[cfg(target_os = "linux")]
impl Default for WallSteps {
    fn default() -> Self {
        Self {
            offset0: realtime_minus_monotonic_100ns(),
        }
    }
}

#[cfg(target_os = "linux")]
impl WallSteps {
    /// The wall clock's net step since [`Self::default`] (100 ns, signed).
    pub fn steps_100ns(&self) -> i64 {
        realtime_minus_monotonic_100ns() - self.offset0
    }

    /// Test only (the receiver's tests, which need the codec): as if the wall clock had stepped
    /// by `by_100ns` since this was made.
    #[cfg(all(test, feature = "jxs"))]
    pub(crate) fn stepped(self, by_100ns: i64) -> Self {
        Self {
            offset0: self.offset0 - by_100ns,
        }
    }
}

/// The meter (one camera).
#[derive(Debug, Default, Clone)]
pub struct CongestionMeter {
    /// This period's `d` values and whole-frame spans (100 ns).
    delays: Vec<i64>,
    spans: Vec<i64>,
}

/// One period's report fields (microseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CongestionSample {
    pub delay_mean_us: Option<i32>,
    pub delay_spread_us: Option<u32>,
    pub span_p50_us: Option<u32>,
}

/// Nearest-rank percentile of a sorted, non-empty slice.
fn rank(sorted: &[i64], p: usize) -> i64 {
    let n = sorted.len();
    sorted[((n * p).div_ceil(100)).clamp(1, n) - 1]
}

fn to_u32_us(v_100ns: i64) -> u32 {
    (v_100ns.max(0) / 10).min(u32::MAX as i64 - 1) as u32
}

impl CongestionMeter {
    /// One finished frame: its timecode, its first / last datagram arrival (all 100 ns) and its
    /// lost slices. A frame with no arrival (`first == 0`) says nothing.
    pub fn note_frame(&mut self, timecode_100ns: u64, first: i64, last: i64, lost: u32) {
        if first <= 0 || timecode_100ns == 0 {
            return;
        }
        self.delays
            .push(first.saturating_sub(timecode_100ns.min(i64::MAX as u64) as i64));
        if lost == 0 && last >= first {
            self.spans.push(last - first);
        }
    }

    /// The period just ended (module doc), then a fresh period.
    pub fn take(&mut self) -> CongestionSample {
        let mut out = CongestionSample::default();
        if !self.spans.is_empty() {
            self.spans.sort_unstable();
            out.span_p50_us = Some(to_u32_us(rank(&self.spans, 50)));
        }
        if !self.delays.is_empty() {
            self.delays.sort_unstable();
            let sum: i128 = self.delays.iter().map(|d| *d as i128).sum();
            let mean = (sum / self.delays.len() as i128 / 10) as i64;
            out.delay_mean_us = Some(mean.clamp(i32::MIN as i64 + 1, i32::MAX as i64) as i32);
            out.delay_spread_us = Some(to_u32_us(rank(&self.delays, 90) - rank(&self.delays, 10)));
        }
        self.delays.clear();
        self.spans.clear();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TC0: u64 = 17_617_300_000_000_000;

    #[test]
    fn a_period_reports_its_delay_mean_spread_and_whole_frame_span() {
        let mut m = CongestionMeter::default();
        // the receiver clock 3 s ahead: the delay carries the offset, the sender removes it
        for k in 0..30u64 {
            let tc = TC0 + k * 333_333;
            let first = tc as i64 + 30_000_000 + 40_000 + (k as i64 % 10) * 1_000;
            m.note_frame(tc, first, first + 180_000, 0);
        }
        let s = m.take();
        assert_eq!(s.span_p50_us, Some(18_000));
        // delays 4.0..4.9 ms above the offset: mean = 3_004_450 us, p10..p90 = 0.8 ms
        assert_eq!(s.delay_mean_us, Some(3_004_450));
        assert_eq!(s.delay_spread_us, Some(800));
        assert_eq!(m.take(), CongestionSample::default(), "a fresh period");
    }

    #[test]
    fn lossy_frames_count_for_the_delay_not_the_span_and_no_arrival_says_nothing() {
        let mut m = CongestionMeter::default();
        m.note_frame(TC0, TC0 as i64 + 40_000, TC0 as i64 + 90_000, 2);
        let s = m.take();
        assert_eq!(s.span_p50_us, None);
        assert_eq!((s.delay_mean_us, s.delay_spread_us), (Some(4_000), Some(0)));
        m.note_frame(TC0, 0, 0, 69);
        assert_eq!(m.take(), CongestionSample::default());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_wall_has_not_stepped_since_it_was_read() {
        let w = WallSteps::default();
        assert!(w.steps_100ns().abs() < 10_000, "{}", w.steps_100ns());
    }

    #[test]
    fn a_receiver_clock_behind_the_sender_gives_a_negative_delay() {
        let mut m = CongestionMeter::default();
        m.note_frame(TC0, TC0 as i64 - 20_000, TC0 as i64, 0);
        assert_eq!(m.take().delay_mean_us, Some(-2_000));
    }
}
