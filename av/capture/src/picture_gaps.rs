//! vstack#93: pictures missing in a capture's own timestamps, the loss a V4L2 sequence gap does not
//! show (camera-box#1387: `capture_lost` counts a slow source clock and a lost picture alike).
//!
//! The counter keeps the source's slot line: the time of the slot the newest frame sat on and the
//! period, seeded from the negotiated rate (or the trimmed mean of the first [`RING`] intervals) and
//! locked to the source's own clock (phase and period follow each frame within [`INLIER`] of a
//! slot). Each frame moves the line by the whole slots its time spans; slots beyond its sequence
//! step are pictures the device never delivered. Their running total (`excess`) rises only for
//! good once [`CONFIRM`] frames in a row show it: a frame delivered late, and the smaller delays
//! behind it, fall back to the line by themselves. A raise is held [`HOLD`] frames before it
//! counts: if the source's rate changed in that time (the trimmed mean of the last [`RING`]
//! intervals more than [`RELOCK`] off the period), the line is re-seeded at that rate and the held
//! raises are dropped, since every frame of a slower source spans more than one old slot. The ring
//! relocks only when its kept intervals are [`TIGHT`] (one rate): a burst of single losses is
//! counted, not taken for a slower source, and a rate change relocks once the ring is all new. The
//! level falls only when [`CONFIRM`] frames are all below it (a faster source), never for one early
//! frame, and a fall takes back raises still held (frames worked off back to back after a stall).
//!
//! What timestamps cannot tell (PR 94 reviews):
//! - a phase step later than half a period reads as one lost picture, and one earlier within
//!   [`HOLD`] frames of a real loss takes that loss back;
//! - jitter past ~0.2 P (3 ms at 60 fps) reads false losses, and 1 ms or more of it can leak a few
//!   around a 60 -> 50 fps change (the ring turns tight after the hold);
//! - a real loss within [`HOLD`] frames before a rate change is dropped;
//! - half the pictures missing for 28 frames or more (latch-halving) is a rate change: it reads
//!   none from then on (the capture rate shows it);
//! - a source whose intervals alternate (50 fps on 60 Hz slots, 24 fps as 2:3) never relocks and
//!   counts every empty slot of the negotiated rate;
//! - a card on its own clock that skips a slot when a slower source has no new picture.
//!
//! A pause without signal counts all its periods: those pictures never came.

use std::collections::VecDeque;

/// Frames in a row that must show a raise of the missing total before it is real.
pub const CONFIRM: usize = 3;

/// Frames a confirmed raise waits before it counts (a rate change in that time drops it): longer
/// than the one [`RING`] a rate change takes to relock.
pub const HOLD: u64 = 64;

/// Intervals (sequence step 1) the period is checked against (and seeded from, with no rate).
pub const RING: usize = 32;

/// The shortest and the longest [`TRIM`] intervals of the ring are left out of its mean (a stall,
/// a late frame's long and short interval, heavy jitter).
pub const TRIM: usize = 4;

/// The share of a period a frame may sit off its slot and still steer the line.
pub const INLIER: f64 = 0.25;

/// The kept intervals of a ring at one rate lie within this share of their mean: a ring mixing
/// periods (a burst of losses, a rate change half way through) never re-seeds the line.
pub const TIGHT: f64 = 0.25;

/// The share off the period at which the ring's trimmed mean re-seeds the line (60 -> 50 fps is
/// 20 %; a source clock is off by ppm).
pub const RELOCK: f64 = 0.05;

/// A larger forward sequence step is a new start (a stream restart), not an interval.
pub const MAX_STEP: u32 = 1 << 16;

/// How much of a frame's offset from its slot moves the line's phase, and its period.
const PHASE_GAIN: f64 = 0.125;
const PERIOD_GAIN: f64 = 0.004;

/// Pictures missing in a capture's timestamps beyond its sequence gaps.
#[derive(Debug, Clone)]
pub struct PictureGaps {
    period_ns: Option<f64>,
    last: Option<(u32, u64)>,
    line_ns: f64,
    excess: i64,
    recent: VecDeque<i64>,
    level: i64,
    held: VecDeque<(u64, u64)>,
    frames: u64,
    intervals: VecDeque<u64>,
    missing: u64,
}

impl PictureGaps {
    /// A counter for a stream negotiated at `nominal_period_ns` (`None` or 0: seed from the first
    /// [`RING`] intervals).
    pub fn new(nominal_period_ns: Option<f64>) -> Self {
        Self {
            period_ns: nominal_period_ns.filter(|p| p.is_finite() && *p > 0.0),
            last: None,
            line_ns: 0.0,
            excess: 0,
            recent: VecDeque::with_capacity(CONFIRM),
            level: 0,
            held: VecDeque::with_capacity(HOLD as usize),
            frames: 0,
            intervals: VecDeque::with_capacity(RING),
            missing: 0,
        }
    }

    /// One delivered frame: its V4L2 sequence and its capture time (monotonic ns, 0 = none). A
    /// frame with no time, a sequence that steps back or jumps past [`MAX_STEP`], and a time that
    /// did not advance start a new run on that frame (raises already confirmed still count).
    pub fn note(&mut self, sequence: u32, capture_ns: u64) {
        if capture_ns == 0 {
            self.last = None;
            return;
        }
        let Some((last_seq, last_ns)) = self.last.replace((sequence, capture_ns)) else {
            self.new_run(capture_ns);
            return;
        };
        let step = sequence.wrapping_sub(last_seq);
        if step == 0 || step > MAX_STEP || capture_ns <= last_ns {
            self.new_run(capture_ns);
            return;
        }
        if step == 1 {
            if self.intervals.len() == RING {
                self.intervals.pop_front();
            }
            self.intervals.push_back(capture_ns - last_ns);
        }
        let mean = (self.intervals.len() == RING)
            .then(|| {
                // on the capture path: a copy on the stack, never an allocation per frame
                let mut sorted = [0u64; RING];
                for (slot, dt) in sorted.iter_mut().zip(&self.intervals) {
                    *slot = *dt;
                }
                sorted.sort_unstable();
                let kept = &sorted[TRIM..RING - TRIM];
                let mean = kept.iter().sum::<u64>() as f64 / kept.len() as f64;
                // only a ring of one rate: a mix of P and 2 P intervals is a burst of losses
                ((kept[kept.len() - 1] - kept[0]) as f64 <= TIGHT * mean).then_some(mean)
            })
            .flatten();
        let period = match (self.period_ns, mean) {
            (Some(p), Some(m)) if !(1.0 - RELOCK..=1.0 + RELOCK).contains(&(m / p)) => None,
            (Some(p), _) => Some(p),
            (None, _) => None,
        };
        let Some(period) = period else {
            // no rate yet, or the source's rate changed: seed the line here, drop what it raised,
            // and read the next ring on the new line only
            if let Some(m) = mean {
                self.period_ns = Some(m);
                self.held.clear();
                self.intervals.clear();
                self.new_run(capture_ns);
            }
            return;
        };
        self.frames += 1;
        let t = capture_ns as f64;
        let slots = ((t - self.line_ns) / period).round().max(0.0);
        self.line_ns += slots * period;
        let off = t - self.line_ns;
        if (-INLIER * period..INLIER * period).contains(&off) {
            self.line_ns += off * PHASE_GAIN;
            self.period_ns = Some(period + off * PERIOD_GAIN);
        }
        self.excess += slots as i64 - i64::from(step);
        if self.recent.len() == CONFIRM {
            self.recent.pop_front();
        }
        self.recent.push_back(self.excess);
        if self.recent.len() == CONFIRM {
            // a level moves only when all CONFIRM frames are past it: up = pictures missing,
            // down = a faster source (an early frame alone moves nothing)
            let low = self.recent.iter().copied().min().unwrap_or(self.level);
            let high = self.recent.iter().copied().max().unwrap_or(self.level);
            let next = self.level.clamp(low, high);
            // a fall takes back the raises still held, newest first: frames worked off back to
            // back after a stall rise above the level and fall again
            let mut fall = (self.level - next).max(0) as u64;
            for (_, n) in self.held.iter_mut().rev() {
                let back = fall.min(*n);
                *n -= back;
                fall -= back;
            }
            self.held
                .push_back((self.frames, (next - self.level).max(0) as u64));
            self.level = next;
        }
        while let Some(&(at, n)) = self.held.front() {
            if at + HOLD > self.frames {
                break;
            }
            self.missing += n;
            self.held.pop_front();
        }
    }

    /// A new run starts on the frame at `capture_ns`: its line, the raises confirmed so far count.
    fn new_run(&mut self, capture_ns: u64) {
        self.missing += self.held.drain(..).map(|(_, n)| n).sum::<u64>();
        self.line_ns = capture_ns as f64;
        self.excess = 0;
        self.level = 0;
        self.recent.clear();
    }

    /// Pictures missing so far that have counted.
    pub fn missing(&self) -> u64 {
        self.missing
    }

    /// The source's period the slot line runs at, once known.
    pub fn period_ns(&self) -> Option<f64> {
        self.period_ns
    }
}

#[cfg(test)]
#[path = "picture_gaps_tests.rs"]
mod tests;
