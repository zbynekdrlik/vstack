//! What an application can hand in: a sender that is not always there, and has no picture for some slots.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::ensure;
use grid_source::{Arrivals, Arrived, Decoded, Origin, Picture, Signal, Size, Source, Traffic};
use rig_core::slots::{Slot, Ticks};

use crate::common::*;

/// It is found at the third attempt, and it has a picture for every second slot.
struct Late(Arc<AtomicU32>);

impl Origin for Late {
    fn open(&self, _: &str) -> anyhow::Result<Box<dyn Arrivals>> {
        let attempts = self.0.fetch_add(1, Ordering::Relaxed) + 1;
        ensure!(attempts >= 3, "nobody is there");
        Ok(Box::new(Half {
            ticks: Ticks::new(grid()),
            received: 0,
        }))
    }

    fn has_to_open(&self) -> bool {
        false
    }

    fn fills_every_slot(&self) -> bool {
        false
    }
}

struct Half {
    ticks: Ticks,
    received: u64,
}

impl Arrivals for Half {
    fn next(&mut self, _: Duration) -> anyhow::Result<Option<Arrived<'_>>> {
        let slot = self.ticks.wait().slot;
        if slot.0 % 2 == 1 {
            return Ok(None);
        }
        self.received += 1;
        let size = Size {
            width: 2,
            height: 1,
        };
        Ok(Some(Arrived {
            stamp: grid().start_of(slot),
            size,
            picture: Decoded::Whole(Picture {
                y: &[1, 2],
                u: &[3],
                v: &[4],
            }),
        }))
    }

    fn traffic(&mut self) -> Traffic {
        Traffic {
            received: self.received,
            // More than ten seconds of them, by what it says.
            lost: Some(self.received * 400),
            unsent: Some(self.received),
            ..Traffic::default()
        }
    }
}

#[test]
fn a_sender_that_comes_later_is_awaited_and_its_empty_slots_are_no_lost_pictures() {
    let attempts = Arc::new(AtomicU32::new(0));
    let origin = Late(Arc::clone(&attempts));
    let begun = Instant::now();
    let keep = |arrived: &Arrived| Ok::<_, String>(grid().slot_of_stamp(arrived.stamp));
    let source = Source::start("late", origin, grid(), keep, ending()).unwrap();
    assert_eq!(source.signal(), Signal::Off);
    while source.traffic().received < 10 {
        assert!(begun.elapsed() < Duration::from_secs(20), "it never came");
        sleep(Duration::from_millis(5));
    }
    assert!(begun.elapsed() >= Duration::from_secs(2), "once a second");
    assert_eq!(attempts.load(Ordering::Relaxed), 3);
    let shown = source.take(grid().slot_at(Ticks::now()));
    assert!(shown.is_some_and(|Slot(slot)| slot % 2 == 0), "{shown:?}");
    let traffic = source.traffic();
    let expected = Traffic {
        received: traffic.received,
        ..Traffic::default()
    };
    assert_eq!(traffic, expected, "0 would say that nothing was lost");
}
