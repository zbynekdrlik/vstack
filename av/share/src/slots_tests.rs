use super::*;
use crate::header::{self, PixelFormat, ShareSpec};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

/// The writer's end and a reader's mapping of the same header.
fn ring(slots: usize) -> (Ring, HeaderMap) {
    let spec = ShareSpec {
        width: 64,
        height: 36,
        format: PixelFormat::Yuv420,
        slots,
    };
    let (fd, map) = header::create(&spec).expect("create");
    (Ring::new(map, slots), header::open(&fd).expect("open").0)
}

fn info(n: u64) -> PictureInfo {
    PictureInfo {
        grid_ns: n as i64 * -1000,
        timeline_value: n * 10,
    }
}

/// Begin and commit picture `n`; gives its slot.
fn put(ring: &mut Ring, n: u64) -> usize {
    let slot = ring.begin();
    assert_eq!(ring.commit(slot, info(n)).expect("commit"), n);
    slot
}

#[test]
fn a_picture_comes_with_what_the_writer_said() {
    let (mut w, r) = ring(3);
    assert_eq!(newest(r.header(), 3, 7, u64::MAX), None, "nothing yet");
    let slot = w.begin();
    assert_eq!(
        newest(r.header(), 3, 7, u64::MAX),
        None,
        "it is being written"
    );
    w.commit(slot, info(1)).expect("commit");
    let p = newest(r.header(), 3, 7, u64::MAX).expect("a picture");
    assert_eq!((p.slot, p.number), (slot, 1));
    assert_eq!((p.grid_ns, p.timeline_value), (-1000, 10));
    assert_eq!(r.header().offered.0.load(Ordering::Relaxed), 1);
}

#[test]
fn the_writer_goes_round_all_slots_and_never_takes_the_last_one() {
    for slots in 3..=8 {
        let (mut w, r) = ring(slots);
        let mut used = HashSet::new();
        for n in 1..=20 {
            let last = newest(r.header(), slots, 0, u64::MAX);
            // a picture given up and begun again
            let slot = w.begin();
            assert_eq!(w.begin(), slot);
            assert_ne!(Some(slot), last.map(|p| p.slot), "{slots} slots");
            let still = newest(r.header(), slots, 0, u64::MAX);
            assert_eq!(still, last, "the last one stands while the next is written");
            w.commit(slot, info(n)).expect("commit");
            assert_eq!(
                newest(r.header(), slots, 0, u64::MAX).map(|p| p.number),
                Some(n)
            );
            used.insert(slot);
        }
        assert_eq!(used, (0..slots).collect());
    }
}

/// What a reader takes while the card is still at work on the last one.
#[test]
fn the_newest_finished_picture_is_the_last_one_the_timeline_has_reached() {
    let (mut w, r) = ring(4);
    let finished = |reached| newest(r.header(), 4, 0, reached).map(|p| p.number);
    put(&mut w, 1);
    assert_eq!(finished(9), None);
    for n in 2..=5 {
        put(&mut w, n);
    }
    // picture n has the value 10 n; picture 5 took the slot of picture 1
    let got = [10, 19, 20, 49, 50].map(finished);
    assert_eq!(got, [None, None, Some(2), Some(4), Some(5)]);
    w.begin();
    assert_eq!(finished(29), None, "picture 2 is being replaced");
    assert_eq!(finished(30), Some(3));
}

/// Takes what there is after `last`, as a recorder does between two waits. Gives the numbers.
fn record(r: &HeaderMap, slots: usize, last: &mut u64) -> Vec<u64> {
    let mut taken = Vec::new();
    while let Some(p) = after(r.header(), slots, 0, *last) {
        assert!(p.number > *last, "{} after {last}", p.number);
        assert!(still_valid(r.header(), &p, 0));
        assert_eq!(p.grid_ns, info(p.number).grid_ns);
        *last = p.number;
        taken.push(p.number);
    }
    taken
}

#[test]
fn a_late_reader_gets_every_picture_that_still_stands_in_order() {
    // of 20 pictures the reader sleeps during some; the writer has begun the next one each time
    for (sleeps, want) in [
        (5, (1..=20).collect::<Vec<_>>()),
        (12, (1..=4).chain(11..=20).collect()),
    ] {
        let (mut w, r) = ring(8);
        let (mut last, mut taken) = (0, Vec::new());
        assert_eq!(record(&r, 8, &mut last), [], "nothing yet");
        for n in 1..=20 {
            put(&mut w, n);
            w.begin();
            if !(5..5 + sleeps).contains(&n) {
                taken.extend(record(&r, 8, &mut last));
            }
        }
        assert_eq!(taken, want, "asleep during {sleeps}");
    }
}

#[test]
fn a_picture_offered_during_the_look_waits_for_the_next_one() {
    let (mut w, r) = ring(4);
    put(&mut w, 1);
    put(&mut w, 2);
    // as a look sees it that began before picture 2 was offered
    say_offered(&w, 1);
    assert_eq!(after(r.header(), 4, 7, 0).map(|p| p.number), Some(1));
    assert_eq!(after(r.header(), 4, 7, 1), None);
    say_offered(&w, 2);
    let p = after(r.header(), 4, 7, 1).expect("the second");
    assert_eq!((p.number, p.slot, p.timeline_value), (2, 1, 20));
    assert_eq!(after(r.header(), 4, 7, 2), None);
}

fn say_offered(w: &Ring, number: u64) {
    let offered = &w.map.header().offered.0;
    offered.store(number, Ordering::Release);
}

/// The writer goes round as fast as it can. A number the reader does not get has been drawn over.
#[test]
fn a_racing_reader_passes_over_only_what_is_gone() {
    const SLOTS: usize = 8;
    let (mut w, r) = ring(SLOTS);
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        let _stop_at_the_end = SetOnDrop(&stop);
        s.spawn(|| {
            for n in 1.. {
                put(&mut w, n);
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                for _ in 0..n % 64 {
                    std::hint::spin_loop();
                }
            }
        });
        let end = Instant::now() + Duration::from_secs(10);
        let (mut last, mut taken, mut lost) = (0, 0, 0);
        while taken < 5000 || lost < 20 {
            assert!(Instant::now() < end, "{taken} taken, {lost} lost");
            let Some(p) = after(r.header(), SLOTS, 0, last) else {
                std::thread::yield_now(); // the writer may need this processor
                continue;
            };
            assert!(p.number > last);
            if p.number > last + 1 {
                let gone = (last + 1) as usize;
                let slot = &r.header().slots[(gone - 1) % SLOTS];
                let there = slot.generation.load(Ordering::Acquire) == gone as u64;
                assert!(!there, "picture {gone} stands, {} was given", p.number);
                lost += p.number - last - 1;
            }
            // late on purpose now and then, else a quick reader loses none
            if taken % 100 == 0 {
                std::thread::sleep(Duration::from_micros(50));
            }
            last = p.number;
            taken += 1;
        }
    });
}

/// With three slots a picture outlives the two after it.
#[test]
fn a_picture_stands_until_its_slot_is_begun_again() {
    let (mut w, r) = ring(3);
    put(&mut w, 1);
    let p = newest(r.header(), 3, 0, u64::MAX).expect("a picture");
    put(&mut w, 2);
    put(&mut w, 3);
    assert!(still_valid(r.header(), &p, 0));
    let slot = w.begin();
    assert_eq!(slot, p.slot);
    assert!(!still_valid(r.header(), &p, 0), "while it is written");
    w.commit(slot, info(4)).expect("commit");
    assert!(!still_valid(r.header(), &p, 0), "and after");
}

/// A new writer numbers from 1 again, in the same slots.
#[test]
fn a_picture_of_another_connection_is_never_valid() {
    let (mut w, r) = ring(3);
    put(&mut w, 1);
    let p = newest(r.header(), 3, 1, u64::MAX).expect("a picture");
    assert!(still_valid(r.header(), &p, 1));
    assert!(!still_valid(r.header(), &p, 2));
}

#[test]
fn a_wrong_commit_is_refused_and_the_slot_stays_begun() {
    let (mut w, r) = ring(3);
    assert!(matches!(w.commit(0, info(1)), Err(ShareError::NotBegun(0))));
    let slot = w.begin();
    assert!(matches!(
        w.commit(slot + 1, info(1)),
        Err(ShareError::NotBegun(1))
    ));
    // 0 is where a semaphore starts: such a picture would count as finished at once
    let zero = PictureInfo {
        timeline_value: 0,
        ..info(1)
    };
    assert!(w.commit(slot, zero).is_err());
    assert_eq!(newest(r.header(), 3, 0, u64::MAX), None);
    w.commit(slot, info(1)).expect("still begun");
    assert!(
        matches!(w.commit(slot, info(2)), Err(ShareError::NotBegun(_))),
        "once only"
    );
    let slot = w.begin();
    match w.commit(slot, info(1)) {
        Err(ShareError::TimelineNotAhead { value, last }) => assert_eq!((value, last), (10, 10)),
        other => panic!("{other:?}"),
    }
    assert_eq!(w.commit(slot, info(2)).expect("ahead"), 2);
}

struct SetOnDrop<'a>(&'a AtomicBool);

impl Drop for SetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The writer goes round as fast as it can while a reader copies. The card's memory is an array
/// here, filled with the picture's number between begin and commit: what the reader accepts is
/// never a mix, and never another picture than it was told.
#[test]
fn a_racing_reader_never_accepts_a_torn_picture() {
    const SLOTS: usize = 3;
    let (mut w, r) = ring(SLOTS);
    let card: [[AtomicU64; 256]; SLOTS] =
        std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0)));
    let stop = AtomicBool::new(false);
    let (mut accepted, mut refused) = (0, 0);
    std::thread::scope(|s| {
        // also when an assertion fails: the scope waits for the writer
        let _stop_at_the_end = SetOnDrop(&stop);
        s.spawn(|| {
            for n in 1.. {
                let slot = w.begin();
                for word in &card[slot] {
                    word.store(n, Ordering::Relaxed);
                }
                w.commit(slot, info(n)).expect("commit");
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                // time for a reader to finish now and then
                for _ in 0..n % 512 {
                    std::hint::spin_loop();
                }
            }
        });
        let end = Instant::now() + Duration::from_secs(10);
        while accepted < 2000 || refused < 200 {
            assert!(Instant::now() < end, "{accepted} taken, {refused} refused");
            let Some(p) = newest(r.header(), SLOTS, 0, u64::MAX) else {
                continue;
            };
            assert_eq!(p.grid_ns, info(p.number).grid_ns, "another picture's time");
            assert_eq!(p.timeline_value, info(p.number).timeline_value);
            let copy: Vec<u64> = card[p.slot]
                .iter()
                .map(|word| word.load(Ordering::Relaxed))
                .collect();
            if (accepted + refused) % 4 == 0 {
                std::thread::yield_now();
            }
            if still_valid(r.header(), &p, 0) {
                accepted += 1;
                let whole = copy.iter().all(|&v| v == p.number);
                assert!(whole, "a torn picture was accepted");
            } else {
                refused += 1;
            }
        }
    });
}
