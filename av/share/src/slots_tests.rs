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
