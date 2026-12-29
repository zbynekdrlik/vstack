use std::time::Duration;

/// Reads the card's time stamps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Clock {
    /// The bits of a time stamp that count.
    mask: u64,
    nanoseconds: f64,
}

impl Clock {
    /// `None` when the queue has no time stamps.
    pub(crate) fn new(valid_bits: u32, nanoseconds: f32) -> Option<Self> {
        let unused = 64_u32.checked_sub(valid_bits)?;
        Some(Self {
            mask: u64::MAX.checked_shr(unused)?,
            nanoseconds: f64::from(nanoseconds),
        })
    }

    /// The time between two stamps, also when the count started again from 0 in between.
    pub(crate) fn between(self, from: u64, to: u64) -> Duration {
        let ticks = to.wrapping_sub(from) & self.mask;
        Duration::from_nanos((ticks as f64 * self.nanoseconds) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_stamps_become_times() {
        assert_eq!(Clock::new(0, 1.0), None);
        let clock = Clock::new(64, 2.0).unwrap();
        assert_eq!(clock.between(1_000, 1_500), Duration::from_micros(1));
        // A count of 36 bits that started again.
        let short = Clock::new(36, 1.0).unwrap();
        assert_eq!(short.between((1 << 36) - 10, 20), Duration::from_nanos(30));
    }
}
