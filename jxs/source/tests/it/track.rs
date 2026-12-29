use std::rc::Rc;

use grid_source::{Counts, Signal, Track};
use rig_core::slots::Slot;

/// The cameras' slot shown now is this many slots old.
const DELAY: u64 = 3;

/// A camera and the program that shows it, one slot after another.
struct Rig {
    track: Track<u64>,
    now: u64,
}

impl Rig {
    fn new() -> Self {
        Self {
            track: Track::new(30),
            now: 1000,
        }
    }

    /// One slot passes: the pictures captured in `slots` come, then the program asks for its own.
    /// A picture is the number of its slot.
    fn slot(&mut self, slots: &[u64]) -> Option<u64> {
        self.now += 1;
        for s in slots {
            self.track.put(Slot(*s), Slot(self.now), *s);
        }
        self.track.take(Slot(self.now - DELAY)).copied()
    }

    /// Slots in which the camera works as it should: a picture comes one slot after its capture.
    fn good(&mut self, slots: u64) {
        for _ in 0..slots {
            let picture = self.now;
            self.slot(&[picture]);
        }
    }

    fn silent(&mut self, slots: u64) {
        for _ in 0..slots {
            self.slot(&[]);
        }
    }
}

#[test]
fn every_slot_shows_the_picture_captured_in_its_own() {
    let mut rig = Rig::new();
    rig.good(5);
    for _ in 0..100 {
        let captured = rig.now;
        assert_eq!(rig.slot(&[captured]), Some(captured + 1 - DELAY));
    }
    let counts = rig.track.counts();
    assert_eq!(
        (counts.repeated, counts.dropped, counts.off_clock),
        (0, 0, 0)
    );
    assert_eq!(rig.track.signal(), Signal::Ok);
}

#[test]
fn before_the_first_picture_there_is_none() {
    let mut rig = Rig::new();
    assert_eq!(rig.slot(&[]), None);
    assert_eq!(rig.track.signal(), Signal::Off);
    assert_eq!(rig.track.counts(), Counts::default());
}

#[test]
fn a_missing_picture_repeats_the_last_one() {
    let mut rig = Rig::new();
    rig.slot(&[1000]);
    assert_eq!(rig.slot(&[]), None, "999 is wanted, 1000 waits");
    assert_eq!(rig.slot(&[1002]), Some(1000));
    assert_eq!(rig.slot(&[]), Some(1000), "1001 never came");
    assert_eq!(rig.slot(&[]), Some(1002));
    assert_eq!(rig.track.counts().repeated, 1);
    assert_eq!(rig.track.counts().new, 2);
}

#[test]
fn pictures_out_of_order_find_their_places() {
    let mut rig = Rig::new();
    assert_eq!(rig.slot(&[1000, 998, 999]), Some(998));
    assert_eq!(rig.slot(&[]), Some(999));
    assert_eq!(rig.slot(&[]), Some(1000));
    assert_eq!(rig.track.counts().dropped, 0);
}

#[test]
fn a_picture_after_its_turn_is_shown_only_when_nothing_newer_was() {
    let mut rig = Rig::new();
    assert_eq!(rig.slot(&[998]), Some(998));
    assert_eq!(rig.slot(&[]), Some(998));
    // 999 missed the slot before; the wanted 1000 is not here, so 999 is still news.
    assert_eq!(rig.slot(&[999]), Some(999));
    assert_eq!(
        rig.slot(&[1000, 1001]),
        Some(1001),
        "1000 has nothing to give"
    );
    assert_eq!(rig.slot(&[1000]), Some(1001), "never back in time");
    let counts = rig.track.counts();
    assert_eq!((counts.dropped, counts.surplus), (2, 0));
}

#[test]
fn of_two_pictures_of_one_slot_the_later_one_counts() {
    let mut track = Track::new(30);
    let first = Rc::new("first");
    track.put(Slot(1000), Slot(1001), Rc::clone(&first));
    track.put(Slot(1000), Slot(1001), Rc::new("second"));
    assert_eq!(Rc::strong_count(&first), 1, "the first is let go at once");
    assert_eq!(track.take(Slot(1000)).map(|p| **p), Some("second"));
    let counts = track.counts();
    assert_eq!((counts.dropped, counts.surplus), (1, 1));
}

#[test]
fn asking_twice_for_a_slot_changes_nothing() {
    let mut track = Track::new(30);
    track.put(Slot(1000), Slot(1001), 1000);
    track.put(Slot(1001), Slot(1001), 1001);
    assert_eq!(track.take(Slot(1000)), Some(&1000));
    assert_eq!(track.take(Slot(1000)), Some(&1000));
    assert_eq!(track.take(Slot(1001)), Some(&1001));
    assert_eq!(track.counts().dropped, 0);
}

#[test]
fn a_picture_is_let_go_when_no_slot_can_need_it() {
    let mut track = Track::new(30);
    let pictures: Vec<_> = (1000..1003).map(Rc::new).collect();
    for p in &pictures {
        track.put(Slot(**p), Slot(1003), Rc::clone(p));
    }
    track.take(Slot(1001));
    let held: Vec<_> = pictures.iter().map(|p| Rc::strong_count(p) - 1).collect();
    assert_eq!(held, [0, 1, 1]);
}

#[test]
fn half_a_second_without_a_picture_is_a_lost_camera() {
    let mut rig = Rig::new();
    rig.good(40);
    // Two more pictures wait for their slots.
    rig.silent(2 + 14);
    assert_ne!(rig.track.signal(), Signal::Lost);
    rig.silent(1);
    assert_eq!(rig.track.signal(), Signal::Lost);
    assert_eq!(rig.slot(&[]), Some(1039), "its last picture stays");
}

#[test]
fn the_silence_is_counted_from_the_last_new_picture() {
    let mut rig = Rig::new();
    rig.silent(3);
    assert_eq!(rig.track.silence(), 0, "none has come yet");
    rig.good(10);
    assert_eq!(rig.track.silence(), 0);
    // Two more pictures wait for their slots.
    rig.silent(2 + 5);
    assert_eq!(rig.track.silence(), 5);
    rig.good(3);
    assert_eq!(rig.track.silence(), 0, "it is here again");
}

#[test]
fn a_camera_that_returns_is_well_at_once() {
    let mut rig = Rig::new();
    rig.good(40);
    rig.silent(100);
    rig.good(2);
    assert_eq!(rig.track.signal(), Signal::Lost, "its picture still waits");
    rig.good(1);
    assert_eq!(rig.track.signal(), Signal::Ok);
}

#[test]
fn one_missed_picture_is_no_news_but_three_in_a_second_are() {
    let mut rig = Rig::new();
    rig.good(40);
    for _ in 0..2 {
        rig.silent(1);
        rig.good(9);
    }
    assert_eq!(rig.track.signal(), Signal::Ok);
    rig.silent(1);
    rig.good(2);
    assert_eq!(rig.track.signal(), Signal::Late);
    rig.good(29);
    assert_eq!(rig.track.signal(), Signal::Late, "a second is not over");
    rig.good(1);
    assert_eq!(rig.track.signal(), Signal::Ok);
}

#[test]
fn pictures_that_always_come_too_late_are_shown_and_told() {
    let mut rig = Rig::new();
    for _ in 0..40 {
        let captured = rig.now - DELAY;
        assert_eq!(rig.slot(&[captured]), Some(captured));
    }
    assert_eq!(rig.track.signal(), Signal::Late);
}

#[test]
fn a_camera_with_a_wrong_clock_is_shown_as_it_comes() {
    // An hour ahead, an hour behind, and the first stamps outside the allowed second.
    for stamp in [109_000_i64, -107_000, 2, -31] {
        let mut rig = Rig::new();
        // The program runs before the first picture comes.
        rig.track.take(Slot(rig.now + 200_000 - DELAY));
        for _ in 0..40 {
            let stamp = (rig.now as i64 + 200_000 + stamp) as u64;
            let picture = rig.now;
            rig.now += 1;
            let now = Slot(rig.now + 200_000);
            // The stamp is counted from the slot in which the picture comes.
            rig.track.put(Slot(stamp + 1), now, picture);
            assert_eq!(rig.track.take(now.back(DELAY)), Some(&picture), "{stamp}");
        }
        assert_eq!(rig.track.counts().off_clock, 40, "{stamp}");
        assert_eq!(rig.track.signal(), Signal::Late, "{stamp}");
    }
}

#[test]
fn the_last_stamps_inside_the_allowed_second_are_on_our_clock() {
    let mut track = Track::new(30);
    track.put(Slot(1001), Slot(1000), "the next slot");
    track.put(Slot(970), Slot(1000), "a second ago");
    assert_eq!(track.counts().off_clock, 0);
    assert_eq!(track.take(Slot(970)), Some(&"a second ago"));
    assert_eq!(track.take(Slot(1001)), Some(&"the next slot"));
}

#[test]
fn a_clock_set_back_keeps_the_picture_and_goes_on() {
    let mut rig = Rig::new();
    rig.good(40);
    rig.now -= 500;
    assert_eq!(rig.slot(&[]), Some(1038));
    let captured = rig.now;
    assert_eq!(rig.slot(&[captured]), Some(1039));
    assert_eq!(rig.slot(&[]), Some(1039), "none came for this slot");
    assert_eq!(rig.slot(&[]), Some(captured));
    assert_eq!(rig.track.counts().dropped, 0);
}

/// `dsync` sets the clocks of the cameras and of this computer back in the same moment, by 200 ms or more.
#[test]
fn a_clock_set_back_loses_no_picture() {
    const STEP: u64 = 50;
    // Whether the picture of that slot comes after the step, and whether the program asks by the new time. It may
    // have begun to wait before the step.
    let moments = [(true, true), (false, true), (true, false), (false, false)];
    for back in [6, 18, 29, 500, 108_000] {
        for travels in 0..DELAY {
            for (put_after, take_after) in moments {
                let case = format!("{back} back, {travels} on the way, {put_after} {take_after}");
                let mut track = Track::new(30);
                for real in DELAY..200 {
                    let clock = |is_after| {
                        let is_new = real > STEP || (real == STEP && is_after);
                        Slot(200_000 + real - if is_new { back } else { 0 })
                    };
                    let captured = real - travels;
                    let is_new = captured > STEP;
                    let stamp = Slot(200_000 + captured - if is_new { back } else { 0 });
                    track.put(stamp, clock(put_after), captured);
                    let shown = track.take(clock(take_after).back(DELAY)).copied();
                    if real >= 2 * DELAY {
                        assert_eq!(shown, Some(real - DELAY), "{case}");
                    }
                }
                let counts = track.counts();
                let lost = (counts.repeated, counts.dropped, counts.off_clock);
                assert_eq!(lost, (0, 0, 0), "{case}");
                assert_eq!(track.signal(), Signal::Ok, "{case}");
            }
        }
    }
}

/// The thread of the program and that of the camera look at the clock one after the other.
#[test]
fn a_slot_that_is_asked_for_a_moment_too_early_is_no_clock_set_back() {
    let mut track = Track::new(30);
    for slot in 1000..1100 {
        track.take(Slot(slot + 1));
        track.put(Slot(slot), Slot(slot), slot);
        assert_eq!(track.take(Slot(slot + 1)), Some(&slot));
    }
    assert_eq!(track.counts().dropped, 0);
}

/// Of the first picture with an older stamp nobody knows whether it is a straggler. With the second one what waits by
/// the old time of the camera has no turn any more.
#[test]
fn a_camera_whose_own_clock_is_set_back_goes_on_with_its_newest_pictures() {
    let mut track = Track::new(30);
    let mut seen = Vec::new();
    for now in 1000..1040 {
        let captured = now - 1;
        let back = if captured >= 1030 { 6 } else { 0 };
        track.put(Slot(captured - back), Slot(now), captured);
        seen.extend(track.take(Slot(now - DELAY)).copied());
    }
    assert_eq!(seen[25..32], [1024, 1025, 1026, 1027, 1028, 1031, 1032]);
    assert_eq!(track.counts().dropped, 2);
}

#[test]
fn a_clock_set_back_and_forwards_again_keeps_no_picture_for_ever() {
    let mut track = Track::new(30);
    let picture = Rc::new("of a time that nobody asked for");
    track.take(Slot(1000));
    track.put(Slot(982), Slot(982), Rc::clone(&picture));
    assert_eq!(Rc::strong_count(&picture), 2);
    track.put(Slot(1001), Slot(1002), Rc::new("the next one"));
    assert_eq!(**track.take(Slot(1001)).unwrap(), "the next one");
    assert_eq!(Rc::strong_count(&picture), 1);
    assert_eq!(track.counts().dropped, 1);
}

/// The program stood still for longer than the step, so it never asks for a slot before its last one.
#[test]
fn a_page_that_paints_once_is_seen_also_after_a_clock_set_back() {
    let mut track = Track::new(30);
    track.take(Slot(1000));
    track.put(Slot(998), Slot(998), "painted");
    // It may have begun to wait before the step.
    assert_eq!(track.take(Slot(1001)), None);
    assert_eq!(track.take(Slot(1002)), Some(&"painted"));
    // The next step finds nothing of this one.
    track.put(Slot(995), Slot(995), "painted anew");
    assert_eq!(track.take(Slot(1003)), Some(&"painted"));
    assert_eq!(track.take(Slot(995)), Some(&"painted anew"));
}

#[test]
fn pictures_of_the_old_and_the_new_time_come_in_any_order() {
    let mut track = Track::new(30);
    track.take(Slot(1000));
    track.put(Slot(996), Slot(997), "of the new time");
    track.put(Slot(1001), Slot(997), "of the old time");
    assert_eq!(track.take(Slot(995)), Some(&"of the old time"));
    assert_eq!(track.take(Slot(996)), Some(&"of the new time"));
}

#[test]
fn after_a_clock_set_back_the_picture_on_air_is_older_than_the_next_one() {
    let mut track = Track::new(30);
    track.put(Slot(1000), Slot(1001), "on air");
    track.take(Slot(1000));
    assert_eq!(track.take(Slot(995)), Some(&"on air"));
    track.put(Slot(996), Slot(997), "the next one");
    assert_eq!(track.take(Slot(996)), Some(&"the next one"));
    assert_eq!(track.counts().dropped, 0);
}

/// Only the clock of this computer was set back.
#[test]
fn a_camera_that_keeps_the_old_time_is_off_our_clock() {
    let mut rig = Rig::new();
    rig.good(40);
    let stamps = (rig.now..).take(60);
    rig.now -= 18;
    for stamp in stamps {
        rig.slot(&[stamp]);
    }
    let counts = rig.track.counts();
    assert!(counts.off_clock >= 45, "{counts:?}");
    assert_eq!(rig.track.signal(), Signal::Late);
}

#[test]
fn a_camera_whose_clock_is_set_back_a_little_goes_on() {
    // Its stamps are then a part of a second old, which alone is no wrong clock.
    for back in [1, 6, 15, 28] {
        let mut rig = Rig::new();
        rig.good(40);
        let mut last = rig.now - 1 - DELAY;
        let mut repeated = 0;
        for _ in 0..40 {
            let shown = rig.slot(&[rig.now - back]).unwrap();
            repeated += u64::from(shown == last);
            last = shown;
        }
        assert!(repeated <= 2, "set back by {back}: {repeated} repeated");
        assert!(
            last + back + DELAY + 1 >= rig.now,
            "set back by {back}: {last}"
        );
    }
}
