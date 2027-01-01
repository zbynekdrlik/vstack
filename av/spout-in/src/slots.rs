//! Which of the textures a new picture may be written into.
//!
//! Two drive the card: Direct3D 11 writes a texture, wgpu draws from it. A texture is written again
//! only when nobody can still be drawing from it, and the one with the newest picture is never
//! chosen, because that is the one somebody will ask for next. Nobody waits for the card here: when
//! no texture is free, the picture is taken a little later.

/// What is known about one texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    /// The number of the picture in it. They are counted from 1; 0 is none.
    pub picture: u64,
    /// Work that draws from it is not finished.
    pub in_use: bool,
}

/// The newest picture that the card has written completely: all up to `done` are.
pub fn newest(slots: &[Slot], done: u64) -> Option<usize> {
    let whole = |slot: &&(usize, Slot)| (1..=done).contains(&slot.1.picture);
    let slots: Vec<(usize, Slot)> = slots.iter().copied().enumerate().collect();
    let best = slots.iter().filter(whole).max_by_key(|slot| slot.1.picture);
    best.map(|slot| slot.0)
}

/// The texture for the next picture: the one with the oldest, when nobody needs it.
pub fn free(slots: &[Slot], done: u64) -> Option<usize> {
    let newest = newest(slots, done);
    let may = |(at, slot): &(usize, Slot)| {
        // One that the card is still writing will be the newest in a moment.
        Some(*at) != newest && !slot.in_use && slot.picture <= done
    };
    let slots = slots.iter().copied().enumerate().filter(may);
    slots.min_by_key(|slot| slot.1.picture).map(|slot| slot.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots<const N: usize>(pictures: [u64; N]) -> [Slot; N] {
        pictures.map(|picture| Slot {
            picture,
            in_use: false,
        })
    }

    #[test]
    fn an_empty_one_is_written_first() {
        assert_eq!(free(&slots([0, 0, 0]), 0), Some(0));
        assert_eq!(free(&slots([1, 0, 0]), 1), Some(1));
        assert_eq!(free(&slots([1, 2, 0]), 2), Some(2));
    }

    #[test]
    fn then_the_oldest_is_written() {
        assert_eq!(free(&slots([4, 5, 3]), 5), Some(2));
        assert_eq!(free(&slots([4, 5, 6]), 6), Some(0));
    }

    #[test]
    fn the_newest_one_is_kept_for_who_asks_next() {
        let mut three = slots([4, 5, 3]);
        three[0].in_use = true;
        three[2].in_use = true;
        assert_eq!(free(&three, 5), None);
        three[0].in_use = false;
        assert_eq!(free(&three, 5), Some(0));
    }

    #[test]
    fn one_that_is_drawn_from_is_not_written() {
        let mut three = slots([4, 5, 3]);
        three[2].in_use = true;
        assert_eq!(free(&three, 5), Some(0));
    }

    #[test]
    fn one_that_is_being_written_is_neither_shown_nor_written_again() {
        // 6 is on its way: 5 is still the newest whole one.
        let three = slots([4, 5, 6]);
        assert_eq!(newest(&three, 5), Some(1));
        assert_eq!(free(&three, 5), Some(0));
        // Both others are on their way.
        let three = slots([7, 5, 6]);
        assert_eq!(newest(&three, 5), Some(1));
        assert_eq!(free(&three, 5), None);
    }

    #[test]
    fn there_is_no_newest_before_the_first() {
        assert_eq!(newest(&slots([0, 0, 0]), 0), None);
        assert_eq!(newest(&slots([1, 0, 0]), 0), None, "it is being written");
        assert_eq!(newest(&slots([1, 0, 0]), 1), Some(0));
        assert_eq!(newest(&[], 3), None);
    }
}
