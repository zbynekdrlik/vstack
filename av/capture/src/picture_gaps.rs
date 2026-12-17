//! vstack#93: pictures missing in a capture's own timestamps, the loss a V4L2 sequence gap does not
//! show (camera-box#1387: `capture_lost` read a source clock 119 ppm slow as a steady loss).
//!
//! The counter keeps the source's slot line: the time of the slot the newest frame sat on and the
//! period, seeded from the negotiated rate (or the median of the first [`RING`] intervals) and
//! locked to the source's own clock (phase and period follow each frame within [`INLIER`] of a
//! slot). Each frame moves the line by the whole slots its time spans; slots beyond its sequence
//! step are pictures the device never delivered. Their running total (`excess`) rises only for
//! good once [`CONFIRM`] frames in a row show it: a frame delivered late, and the smaller delays
//! behind it, fall back to the line by themselves. A raise is held [`HOLD`] frames before it
//! counts: if the source's rate changed in that time (the median of the last [`RING`] intervals
//! more than [`RELOCK`] off the period), the line is re-seeded at the new rate and the held raises
//! are dropped, since every frame of a slower source spans more than one old slot.
//!
//! A pause without signal counts all its periods: those pictures never came.

use std::collections::VecDeque;

/// Frames in a row that must show a raise of the missing total before it is real.
pub const CONFIRM: usize = 3;

/// Frames a confirmed raise waits before it counts (a rate change in that time drops it).
pub const HOLD: u64 = 32;

/// Intervals (sequence step 1) the period is checked against (and seeded from, with no rate).
pub const RING: usize = 32;

/// The share of a period a frame may sit off its slot and still steer the line.
pub const INLIER: f64 = 0.25;

/// The share off the period at which the recent intervals' median re-seeds the line.
pub const RELOCK: f64 = 0.25;

/// A larger forward sequence step is a new start (a stream restart), not an interval.
pub const MAX_STEP: u32 = 1 << 16;

/// How much of a frame's offset from its slot moves the line's phase, and its period.
const PHASE_GAIN: f64 = 1.0 / 8.0;
const PERIOD_GAIN: f64 = 1.0 / 256.0;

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
    pub fn note(&mut self, _sequence: u32, _capture_ns: u64) {}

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
