//! vstack#93: pictures missing in a capture's own timestamps, the loss a V4L2 sequence gap does not
//! show (camera-box#1387: `capture_lost` read a source clock 119 ppm slow as a steady loss).
//!
//! Each interval between two delivered frames is a whole number of the source's periods
//! (`round(dt / period)`); what it holds beyond its sequence step is pictures the device never
//! delivered without counting them. A source clock off by ppm never moves the round, so it never
//! counts. A frame delivered late (a delayed USB completion) makes one long interval and one short
//! one: their +1 and -1 cancel, so an interval's count is settled only by the next one. The period
//! is seeded from the median of the first [`SEED_INTERVALS`] and follows the source slowly.

/// Intervals (sequence step 1) whose median seeds the period.
pub const SEED_INTERVALS: usize = 16;

/// The period follows each on-time interval by 1/`PERIOD_FOLLOW` of its difference.
pub const PERIOD_FOLLOW: f64 = 64.0;

/// Pictures missing in a capture's timestamps beyond its sequence gaps.
#[derive(Debug, Clone, Default)]
pub struct PictureGaps {
    last: Option<(u32, u64)>,
    period_ns: Option<f64>,
    seed: Vec<u64>,
    unsettled: i64,
    missing: u64,
}

impl PictureGaps {
    pub fn new() -> Self {
        Self {
            seed: Vec::with_capacity(SEED_INTERVALS),
            ..Self::default()
        }
    }

    /// One delivered frame: its V4L2 sequence and its capture time (monotonic ns, 0 = none).
    pub fn note(&mut self, _sequence: u32, _capture_ns: u64) {}

    /// Pictures missing so far, settled (an interval counts once the next one has come).
    pub fn missing(&self) -> u64 {
        self.missing
    }

    /// The source's period the intervals are read against, once seeded.
    pub fn period_ns(&self) -> Option<f64> {
        self.period_ns
    }
}

#[cfg(test)]
#[path = "picture_gaps_tests.rs"]
mod tests;
