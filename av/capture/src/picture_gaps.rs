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

/// A larger forward sequence step is a new start (a stream restart), not an interval.
pub const MAX_STEP: u32 = 1 << 16;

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

    /// One delivered frame: its V4L2 sequence and its capture time (monotonic ns, 0 = none). A
    /// frame with no time, a sequence that steps back and a time that did not advance start a
    /// new run (no interval is read across them); the period is kept.
    pub fn note(&mut self, sequence: u32, capture_ns: u64) {
        if capture_ns == 0 {
            self.last = None;
            return;
        }
        let Some((last_seq, last_ns)) = self.last.replace((sequence, capture_ns)) else {
            return;
        };
        let step = sequence.wrapping_sub(last_seq);
        if step == 0 || step > MAX_STEP || capture_ns <= last_ns {
            self.settle();
            self.last = Some((sequence, capture_ns));
            return;
        }
        let dt = capture_ns - last_ns;
        let Some(period) = self.period_ns else {
            if step == 1 {
                self.seed.push(dt);
                if self.seed.len() == SEED_INTERVALS {
                    self.seed.sort_unstable();
                    self.period_ns = Some(self.seed[SEED_INTERVALS / 2] as f64);
                }
            }
            return;
        };
        let missing = (dt as f64 / period).round() as i64 - i64::from(step);
        if step == 1 && missing == 0 {
            self.period_ns = Some(period + (dt as f64 - period) / PERIOD_FOLLOW);
        }
        // a late frame's long interval and the short one after it (or the other way round)
        // cancel; what is left of the earlier one is settled, of the new one waits
        let both = self.unsettled + missing;
        let (earlier, now) = match (self.unsettled.signum(), missing.signum()) {
            (1, -1) => (both.max(0), both.min(0)),
            (-1, 1) => (0, both.max(0)),
            _ => (self.unsettled, missing),
        };
        self.unsettled = earlier;
        self.settle();
        self.unsettled = now;
    }

    /// The interval waiting for the next one counts now (only a positive one is pictures).
    fn settle(&mut self) {
        self.missing += self.unsettled.max(0) as u64;
        self.unsettled = 0;
    }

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
