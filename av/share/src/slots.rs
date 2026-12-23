//! The rules of the slots, a seqlock per slot with the picture itself on the card.
//!
//! Picture `n` (1, 2, 3, ...) goes to slot `(n - 1) % slots`, so the slot written next is never the
//! one published last. The writer sets the slot's generation to 0 before it touches anything of the
//! slot, and to a new value when the picture is offered. A reader that finds the same value before
//! and after its work had that picture and no other.

use std::sync::atomic::{fence, Ordering};

use crate::header::{Header, HeaderMap, SlotHeader};
use crate::ShareError;

/// What the writer says of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureInfo {
    /// The picture's time on the rig's grid.
    pub grid_ns: i64,
    /// The value the writer's timeline semaphore gets when the card has finished the picture.
    /// Above the picture's before.
    pub timeline_value: u64,
}

/// A picture a reader found. It says where the picture is and holds nothing: the writer can come
/// round at any time ([`crate::ShareReader::still_valid`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picture {
    /// Which of the writer's pictures in card memory it is.
    pub slot: usize,
    /// +1 for each picture of this writer, from 1: a larger step = this reader missed some.
    pub number: u64,
    pub grid_ns: i64,
    /// See this value reached on the CPU, with a time limit, before the card gets any work on the
    /// slot.
    pub timeline_value: u64,
    generation: u64,
    /// The connection it came over: another writer's pictures have the same numbers.
    pub(crate) connection: u64,
}

/// The writer's end.
#[derive(Debug)]
pub(crate) struct Ring {
    map: HeaderMap,
    slots: usize,
    /// The number of the last picture offered.
    number: u64,
    /// The slot that is written now.
    begun: Option<usize>,
    /// The timeline value of the last picture offered.
    timeline: u64,
}

impl Ring {
    pub fn new(map: HeaderMap, slots: usize) -> Self {
        Self {
            map,
            slots,
            number: 0,
            begun: None,
            timeline: 0,
        }
    }

    pub fn begin(&mut self) -> usize {
        let index = (self.number % self.slots as u64) as usize;
        let slot = &self.map.header().slots[index];
        // a reader still at work on this slot must see the 0 before anything new in it
        slot.generation.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        self.begun = Some(index);
        index
    }

    pub fn commit(&mut self, slot: usize, info: PictureInfo) -> Result<u64, ShareError> {
        if self.begun != Some(slot) {
            return Err(ShareError::NotBegun(slot));
        }
        if info.timeline_value <= self.timeline {
            return Err(ShareError::TimelineNotAhead {
                value: info.timeline_value,
                last: self.timeline,
            });
        }
        let number = self.number + 1;
        let header = self.map.header();
        let s = &header.slots[slot];
        s.number.store(number, Ordering::Relaxed);
        s.grid_ns.store(info.grid_ns, Ordering::Relaxed);
        s.timeline_value
            .store(info.timeline_value, Ordering::Relaxed);
        // the number never comes back, so it serves as the generation too
        s.generation.store(number, Ordering::Release);
        header.offered.0.store(number, Ordering::Release);
        self.number = number;
        self.timeline = info.timeline_value;
        self.begun = None;
        Ok(number)
    }
}

/// The newest picture whose generation stands and whose timeline value is not above `reached`.
/// `None` = there is none, or the writer went round all the slots while they were read.
pub(crate) fn newest(
    header: &Header,
    slots: usize,
    connection: u64,
    reached: u64,
) -> Option<Picture> {
    standing(header, slots, connection)
        .filter(|p| p.timeline_value <= reached)
        .max_by_key(|p| p.number)
}

/// The oldest picture above `number` whose generation stands. `None` = none was offered yet, or the
/// writer went round all the slots while they were read.
pub(crate) fn after(
    header: &Header,
    slots: usize,
    connection: u64,
    number: u64,
) -> Option<Picture> {
    // The look at the slots is not one moment. Two pictures that are offered during it can be seen
    // as the second one alone, so what comes from now on is left to the next call.
    let offered = header.offered.0.load(Ordering::Acquire);
    standing(header, slots, connection)
        .filter(|p| p.number > number && p.number <= offered)
        .min_by_key(|p| p.number)
}

/// Each slot's picture, when its generation stands.
fn standing(header: &Header, slots: usize, connection: u64) -> impl Iterator<Item = Picture> + '_ {
    let in_use = header.slots.iter().take(slots).enumerate();
    in_use.filter_map(move |(slot, s)| {
        let generation = s.generation.load(Ordering::Acquire);
        let picture = Picture {
            slot,
            number: s.number.load(Ordering::Relaxed),
            grid_ns: s.grid_ns.load(Ordering::Relaxed),
            timeline_value: s.timeline_value.load(Ordering::Relaxed),
            generation,
            connection,
        };
        (generation != 0 && stands(s, generation)).then_some(picture)
    })
}

/// Whether everything read from the picture's slot until now was that picture's.
pub(crate) fn still_valid(header: &Header, picture: &Picture, connection: u64) -> bool {
    let slot = header.slots.get(picture.slot);
    picture.connection == connection && slot.is_some_and(|s| stands(s, picture.generation))
}

fn stands(slot: &SlotHeader, generation: u64) -> bool {
    // what was read before this line stays before the load
    fence(Ordering::Acquire);
    slot.generation.load(Ordering::Relaxed) == generation
}

#[cfg(test)]
#[path = "slots_tests.rs"]
mod tests;
