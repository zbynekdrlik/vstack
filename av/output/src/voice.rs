//! The sound of an output. It has a thread of its own: a picture can take long, and the sound must
//! not wait.

use std::convert::Infallible;
use std::ops::Range;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use av_ndi::ndi::SentSound;
use rig_core::slots::{Grid, Slot, Ticks};
use tracing::warn;

use crate::{Sound, SoundSender, RATE};

/// The shortest wait. A clock that was set says nothing of how long to wait.
const SHORT: Duration = Duration::from_millis(1);
/// The longest one: when the sound is there can change at any time.
const LONG: Duration = Duration::from_millis(100);
/// How many seconds after its slot the sound may still be to come.
const LATEST: u64 = 2;
/// How many seconds of slots it goes after or waits for: as many as the sound can be put off by at once,
/// and one more for a computer that is held up.
const MOST: u64 = LATEST + 1;

/// It ends when it is dropped.
pub struct Voice {
    ends: Option<Sender<Infallible>>,
    thread: Option<JoinHandle<()>>,
}

impl Voice {
    /// Sends the sound from now on, slot after slot.
    pub fn start(
        name: &str,
        grid: Grid,
        sound: Box<dyn Sound>,
        sender: Box<dyn SoundSender>,
    ) -> std::io::Result<Self> {
        let (ends, end) = channel();
        let name = name.to_owned();
        let thread = thread::Builder::new()
            .name("ndi-sound".into())
            .spawn(move || {
                if let Err(why) = speak(grid, sound, sender, &end) {
                    warn!("the sound of {name} does not go out over NDI: {why:#}");
                }
            })?;
        Ok(Self {
            ends: Some(ends),
            thread: Some(thread),
        })
    }

    /// Whether it ended by itself. The log says why.
    pub fn has_ended(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.ends = None;
        if let Some(thread) = self.thread.take() {
            // A panic is in the log already.
            let _ = thread.join();
        }
    }
}

fn speak(
    grid: Grid,
    mut sound: Box<dyn Sound>,
    mut sender: Box<dyn SoundSender>,
    end: &Receiver<Infallible>,
) -> anyhow::Result<()> {
    let mut next = None;
    loop {
        let mut wait = LONG;
        if let Some(newest) = newest(&grid, &*sound, Ticks::now()) {
            let due = due(next, newest, grid.rate());
            for slot in due.clone().map(Slot) {
                let planes = planes(&sound.of(slot)?);
                sender.sound(&SentSound {
                    sample_rate: RATE,
                    channels: 2,
                    planes: &planes,
                    timecode_100ns: grid.start_of(slot) as i64,
                })?;
            }
            let following = Slot(due.end);
            next = Some(following);
            let left = comes(&grid, &*sound, following).saturating_sub(Ticks::now());
            wait = Duration::from_nanos(left.saturating_mul(100)).clamp(SHORT, LONG);
        }
        if end.recv_timeout(wait) == Err(RecvTimeoutError::Disconnected) {
            return Ok(());
        }
    }
}

/// When the sound of a slot can go out, in 100 ns since 1970: it is there, and the slot has begun.
fn comes(grid: &Grid, sound: &dyn Sound, slot: Slot) -> u64 {
    let there = u64::try_from(sound.due_ns(slot)).unwrap_or(0).div_ceil(100);
    there.max(grid.start_of(slot))
}

/// The last slot whose sound can go out. `None` when that of none of the last ones can.
fn newest(grid: &Grid, sound: &dyn Sound, now: u64) -> Option<Slot> {
    let mut slots = (0..=LATEST * grid.rate()).map(|slots| grid.slot_at(now).back(slots));
    slots.find(|slot| comes(grid, sound, *slot) <= now)
}

/// The slots whose sound is to be sent, from the `next` one to the `newest`. There is none while the
/// `next` one is still to come, as after its sound was put off. When the two are more than [`MOST`]
/// seconds from each other, the computer was held up or its clock was set, and it begins anew with the
/// newest.
fn due(next: Option<Slot>, newest: Slot, rate: u64) -> Range<u64> {
    let near = |next: &Slot| next.0.abs_diff(newest.0) <= MOST * rate;
    let next = next.filter(near).unwrap_or(newest).0;
    next..next.max(newest.0 + 1)
}

/// All of the left side, and then all of the right one.
fn planes(frames: &[[f32; 2]]) -> Vec<f32> {
    let side = |n: usize| frames.iter().map(move |frame| frame[n]);
    side(0).chain(side(1)).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use super::*;

    fn grid() -> Grid {
        Grid::new(30.try_into().unwrap())
    }

    /// Sound that is there so many ms after its slot ended.
    struct Late(i64);

    impl Sound for Late {
        fn due_ns(&self, slot: Slot) -> i64 {
            grid().start_ns(slot.next()) + self.0 * 1_000_000
        }

        fn of(&mut self, _: Slot) -> anyhow::Result<Vec<[f32; 2]>> {
            Ok(vec![[0.5, -0.5]; 1600])
        }
    }

    #[test]
    fn sound_goes_slot_after_slot_and_never_from_long_ago() {
        let due = |next: Option<u64>, newest| due(next.map(Slot), Slot(newest), 30);
        assert_eq!(due(None, 100), 100..101);
        assert_eq!(due(Some(100), 100), 100..101);
        assert_eq!(due(Some(98), 100), 98..101);
        assert_eq!(due(Some(101), 100), 101..101, "not twice");
        // Three seconds are 90 slots.
        assert_eq!(due(Some(190), 100), 190..190, "it comes later");
        assert_eq!(due(Some(191), 100), 100..101, "the clock was set back");
        assert_eq!(due(Some(10), 100), 10..101);
        assert_eq!(due(Some(9), 100), 100..101, "it was held up");
    }

    #[test]
    fn the_newest_slot_is_the_last_one_whose_sound_is_there() {
        let grid = grid();
        let begins = grid.start_of(Slot(3000));
        let ms = |ms: u64| begins + ms * 10_000;
        // The slot 3000 ends after 33.3 ms.
        for (late, passed, newest) in [
            (0, 0, Some(2999)),
            (0, 33, Some(2999)),
            (0, 34, Some(3000)),
            (50, 83, Some(2999)),
            (50, 84, Some(3000)),
            // It is there before its picture, and waits for it.
            (-500, 0, Some(3000)),
            (-500, 33, Some(3000)),
            (1950, 0, Some(2940)),
            (3000, 0, None),
        ] {
            let slot = super::newest(&grid, &Late(late), ms(passed));
            assert_eq!(slot, newest.map(Slot), "{late} {passed}");
        }
    }

    /// The network, slow with every sound.
    struct Slow(Sender<()>, Arc<AtomicBool>);

    impl SoundSender for Slow {
        fn sound(&mut self, _: &SentSound) -> anyhow::Result<()> {
            self.0.send(())?;
            thread::sleep(Duration::from_millis(100));
            Ok(())
        }
    }

    impl Drop for Slow {
        fn drop(&mut self) {
            self.1.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn its_end_waits_for_the_sound_that_goes_out() {
        let (began, begins) = channel();
        let is_gone = Arc::new(AtomicBool::new(false));
        let slow = Slow(began, Arc::clone(&is_gone));
        let voice = Voice::start("a name", grid(), Box::new(Late(0)), Box::new(slow)).unwrap();
        let limit = Duration::from_secs(10);
        begins.recv_timeout(limit).unwrap();
        assert!(!voice.has_ended());
        let (ended, end) = channel();
        thread::spawn(move || {
            drop(voice);
            ended.send(is_gone.load(Ordering::Relaxed))
        });
        assert_eq!(end.recv_timeout(limit), Ok(true));
    }

    #[test]
    fn the_sides_of_the_sound_follow_each_other() {
        assert_eq!(planes(&[[1.0, -1.0], [2.0, -2.0]]), [1.0, 2.0, -1.0, -2.0]);
    }
}
