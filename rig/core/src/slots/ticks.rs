use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::grid::{Grid, Slot};

/// The moment when a slot is to be served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tick {
    pub slot: Slot,
    /// Slots that passed since the last tick without one of their own. Those that a clock leaps over when it is
    /// set forward are not among them.
    pub missed: u64,
}

/// Wakes its thread once for every slot of the box's clock, always as long after the start of the slot.
#[derive(Debug)]
pub struct Ticks {
    grid: Grid,
    /// After the start of the slot, in 100 ns.
    delay: u64,
    /// The slot of the last tick, and when it was to be served.
    last: Option<(Slot, Instant)>,
}

impl Ticks {
    pub fn new(grid: Grid) -> Self {
        Self::delayed(grid, Duration::ZERO)
    }

    /// Ticks so long after the start of their slot. It may be more than one slot.
    pub fn delayed(grid: Grid, by: Duration) -> Self {
        Self {
            grid,
            delay: (by.as_nanos() / 100) as u64,
            last: None,
        }
    }

    /// The box's clock, in 100 ns since the Unix epoch.
    pub fn now() -> u64 {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        // A clock before 1970 is a box without a time; the grid then runs from its start.
        since.map_or(0, |t| (t.as_nanos() / 100) as u64)
    }

    /// Sleeps until the next slot is to be served.
    pub fn wait(&mut self) -> Tick {
        self.wait_with(thread::sleep)
    }

    fn wait_with(&mut self, sleep: impl FnOnce(Duration)) -> Tick {
        let now = || Self::now().saturating_sub(self.delay);
        let at = Instant::now();
        // The clock first: when the thread stands still between the two, nothing of it is lost.
        let tick = self.after(now(), Instant::now());
        let left = self.until(tick.slot, now());
        sleep(left);
        // Not when it was really woken: what passes until then is time that it did not have.
        self.last = Some((tick.slot, at + left));
        tick
    }

    /// Never longer than two slots: the clock may be set back at any moment, and the program must
    /// go on.
    fn until(&self, slot: Slot, now: u64) -> Duration {
        let left = self.grid.start_of(slot).saturating_sub(now);
        Duration::from_nanos(left.min(self.grid.slot_length() * 2) * 100)
    }

    /// The tick that follows when the clock says `now`, at the moment `at`.
    fn after(&self, now: u64, at: Instant) -> Tick {
        let next = self.grid.slot_at(now).next();
        let Some((last, served)) = self.last else {
            return Tick {
                slot: next,
                missed: 0,
            };
        };
        // A sleep ended a little early, so the slot already served has not started yet.
        if last == next {
            return Tick {
                slot: next.next(),
                missed: 0,
            };
        }
        // From tick to tick it is a whole number of slots, but for a clock that is set by a part of one.
        let slot = u128::from(self.grid.slot_length() * 100);
        let passes = (at + self.until(next, now)).duration_since(served);
        let ticks = (passes.as_nanos() + slot / 2) / slot;
        // Zero also when the clock was set back, and when the thread stood still after it looked at the clock: that
        // is told by the next tick. Both in the same moment, a step forwards and a stall there, may be told twice.
        let leapt = next.0.saturating_sub(last.0 + 1);
        Tick {
            slot: next,
            missed: leapt.min((ticks as u64).saturating_sub(1)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    /// `ms` after the last tick was served, which was at the start of a slot, when the slot `now` lasts.
    fn after(last: Option<u64>, now: u64, ms: u64) -> (u64, u64) {
        after_with(last, now, ms * 10_000 % 333_333, ms)
    }

    /// The same when the clock says that `now` has lasted for `since`.
    fn after_with(last: Option<u64>, now: u64, since: u64, ms: u64) -> (u64, u64) {
        let grid = Grid::new(NonZeroU32::new(30).unwrap());
        let served = Instant::now();
        let ticks = Ticks {
            last: last.map(|slot| (Slot(slot), served)),
            ..Ticks::new(grid)
        };
        let tick = ticks.after(
            grid.start_of(Slot(now)) + since,
            served + Duration::from_millis(ms),
        );
        (tick.slot.0, tick.missed)
    }

    #[test]
    fn the_next_slot_follows_the_clock() {
        assert_eq!(after(None, 100, 20), (101, 0), "the first tick");
        assert_eq!(after(Some(100), 100, 20), (101, 0));
        assert_eq!(after(Some(101), 100, 20), (102, 0), "woken a little early");
        // 98, 99 and 100 are gone.
        assert_eq!(after(Some(97), 100, 110), (101, 3));
        assert_eq!(after(Some(97), 99, 80), (100, 2));
    }

    /// As on a box that has no time for its thread.
    #[test]
    fn slots_that_pass_while_it_sleeps_too_long_are_missed() {
        let mut ticks = Ticks::new(Grid::new(NonZeroU32::new(30).unwrap()));
        let last = ticks.wait_with(|left| thread::sleep(left + Duration::from_millis(200)));
        let tick = ticks.wait();
        assert_eq!(tick.missed, tick.slot.0 - last.slot.0 - 1);
        assert!(tick.missed >= 5, "{}", tick.missed);
    }

    #[test]
    fn a_slot_is_served_when_the_sleep_was_to_end() {
        let mut ticks = Ticks::new(Grid::new(NonZeroU32::new(30).unwrap()));
        let (began, mut left) = (Instant::now(), Duration::ZERO);
        // It is woken at once.
        ticks.wait_with(|wanted| left = wanted);
        let (_, served) = ticks.last.unwrap();
        assert!(served >= began + left && served <= Instant::now() + left);
    }

    #[test]
    fn a_clock_set_back_does_not_stop_the_ticks() {
        assert_eq!(after(Some(100_000), 100, 20), (101, 0));
    }

    #[test]
    fn a_clock_set_forward_misses_only_what_really_passed() {
        // The next slot is served as long after the last one as always.
        assert_eq!(after(Some(100), 108_100, 20), (108_101, 0));
        assert_eq!(after(Some(100), 108_100, 90), (108_101, 2));
        // It is never a whole number of slots to the last digit.
        assert_eq!(after_with(Some(100), 108_100, 200_000, 19), (108_101, 0));
        assert_eq!(after_with(Some(100), 108_100, 200_000, 21), (108_101, 0));
    }

    /// `dsync` lets it run a little faster or slower.
    #[test]
    fn a_clock_that_is_corrected_slowly_changes_no_count() {
        // By the clock 87 ms have passed.
        assert_eq!(after_with(Some(100), 102, 203_334, 86), (103, 2));
        assert_eq!(after_with(Some(100), 102, 203_334, 88), (103, 2));
    }

    #[test]
    fn a_stall_after_the_look_at_the_clock_is_not_told_twice() {
        assert_eq!(after_with(Some(100), 100, 0, 110), (101, 0));
    }

    #[test]
    fn a_sleep_ends_at_the_start_of_the_slot_or_after_two_slots() {
        let grid = Grid::new(NonZeroU32::new(30).unwrap());
        let ticks = Ticks::new(grid);
        let start = grid.start_of(Slot(30_000));
        assert_eq!(
            ticks.until(Slot(30_000), start - 7),
            Duration::from_nanos(700)
        );
        assert_eq!(ticks.until(Slot(30_000), start + 7), Duration::ZERO);
        let hour = 3600 * 10_000_000;
        assert_eq!(
            ticks.until(Slot(30_000_000), hour).as_millis(),
            66,
            "the clock was set back"
        );
    }

    #[test]
    fn the_clock_counts_in_the_unit_of_the_stamps() {
        let seconds = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
        };
        let before = seconds();
        let now = Ticks::now() / 10_000_000;
        assert!((before..=seconds()).contains(&now), "{now}");
    }

    #[test]
    fn a_delayed_tick_is_for_the_slot_that_began_so_long_ago() {
        let grid = Grid::new(NonZeroU32::new(30).unwrap());
        let next = || grid.slot_at(Ticks::now() - 800_000).next();
        let mut ticks = Ticks::delayed(grid, Duration::from_millis(80));
        let before = next();
        let tick = ticks.wait_with(|_| {});
        assert!((before..=next()).contains(&tick.slot), "{tick:?}");
    }

    #[test]
    fn ticks_come_one_after_another_and_not_before_their_slot() {
        let grid = Grid::new(NonZeroU32::new(30).unwrap());
        // 80 ms are two slots and 13 ms.
        for delay in [0, 80] {
            let mut ticks = Ticks::delayed(grid, Duration::from_millis(delay));
            let mut last = ticks.wait();
            for _ in 0..6 {
                let tick = ticks.wait();
                // A sleep is measured by another clock, so allow it 1 ms.
                let served = grid.start_of(tick.slot) + delay * 10_000;
                assert!(Ticks::now() + 10_000 >= served);
                assert_eq!(tick.slot.0, last.slot.0 + 1 + tick.missed);
                last = tick;
            }
        }
    }
}
