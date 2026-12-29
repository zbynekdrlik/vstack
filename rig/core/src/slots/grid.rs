use std::num::NonZeroU32;

use crate::genlock_grid::{per_second_floor, UNITS_100NS_PER_SECOND as SECOND};

/// The place of a picture on the genlock grid, counted from the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slot(pub u64);

impl Slot {
    pub fn next(self) -> Self {
        Self(self.0 + 1)
    }

    pub fn later(self, slots: u64) -> Self {
        Self(self.0 + slots)
    }

    pub fn back(self, slots: u64) -> Self {
        Self(self.0.saturating_sub(slots))
    }
}

/// The genlock grid all our boxes share. It starts anew with every second. Times are in 100 ns
/// since the Unix epoch, as in the stamps of JPEG XS and NDI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    rate: u64,
}

impl Grid {
    pub fn new(rate: NonZeroU32) -> Self {
        Self {
            rate: u64::from(rate.get()),
        }
    }

    /// Slots in a second.
    pub fn rate(&self) -> u64 {
        self.rate
    }

    /// How long a slot lasts.
    pub fn slot_length(&self) -> u64 {
        SECOND / self.rate
    }

    /// The slot that lasts at `time`.
    pub fn slot_at(&self, time: u64) -> Slot {
        let start = per_second_floor(time, self.rate, SECOND);
        // A start is rounded down to a whole unit, so its number is found by rounding up.
        let in_second = (start % SECOND * self.rate).div_ceil(SECOND);
        Slot(start / SECOND * self.rate + in_second)
    }

    /// The slot a stamp names. A sender whose stamp is a little off still means the nearest one.
    pub fn slot_of_stamp(&self, stamp: u64) -> Slot {
        self.slot_at(stamp + self.slot_length() / 2)
    }

    /// When the slot starts. This is also the stamp of its picture.
    pub fn start_of(&self, slot: Slot) -> u64 {
        slot.0 / self.rate * SECOND + slot.0 % self.rate * SECOND / self.rate
    }

    /// The same in nanoseconds, as the other programs on this computer count.
    pub fn start_ns(&self, slot: Slot) -> i64 {
        (self.start_of(slot) * 100) as i64
    }
}
