use std::num::NonZeroU32;

use rig_core::genlock_grid::{per_second_floor, UNITS_100NS_PER_SECOND as SECOND};
use rig_core::slots::{Grid, Slot};

/// 22.12.2026 13:00:00 UTC.
const DAY: u64 = 1_797_944_400 * SECOND;

fn grid(rate: u32) -> Grid {
    Grid::new(NonZeroU32::new(rate).unwrap())
}

#[test]
fn every_slot_knows_its_start_and_every_start_its_slot() {
    for rate in [24, 25, 30, 50, 60] {
        let grid = grid(rate);
        assert_eq!(grid.rate(), u64::from(rate));
        let first = grid.slot_at(DAY);
        assert_eq!(grid.start_of(first), DAY);
        for n in 0..u64::from(rate) * 2 {
            let slot = Slot(first.0 + n);
            let start = grid.start_of(slot);
            assert_eq!(grid.slot_at(start), slot, "{rate}: the first moment");
            assert_eq!(grid.slot_at(start - 1), slot.back(1), "{rate}: just before");
        }
    }
}

/// The other programs on the box count in nanoseconds.
#[test]
fn a_start_can_be_had_in_nanoseconds() {
    let grid = grid(30);
    let slot = grid.slot_at(DAY).next();
    assert_eq!(grid.start_ns(slot), 1_797_944_400_033_333_300);
}

#[test]
fn a_start_is_the_stamp_the_senders_use() {
    let grid = grid(30);
    for ms in 0..1000 {
        let time = DAY + ms * 10_000;
        let start = grid.start_of(grid.slot_at(time));
        assert_eq!(start, per_second_floor(time, 30, SECOND));
    }
}

#[test]
fn a_stamp_a_little_off_means_the_nearest_slot() {
    let grid = grid(30);
    let slot = grid.slot_at(DAY + SECOND / 2);
    let start = grid.start_of(slot);
    for off in [0, 1, 1_000, 100_000] {
        assert_eq!(grid.slot_of_stamp(start + off), slot);
        assert_eq!(grid.slot_of_stamp(start - off), slot);
    }
    assert_eq!(grid.slot_of_stamp(start + 200_000), slot.next());
}

#[test]
fn slots_are_counted_on_and_back() {
    assert_eq!(Slot(7).next(), Slot(8));
    assert_eq!(Slot(7).later(3), Slot(10));
    assert_eq!(Slot(7).back(3), Slot(4));
    assert_eq!(Slot(7).back(8), Slot(0), "there is none before the first");
}
