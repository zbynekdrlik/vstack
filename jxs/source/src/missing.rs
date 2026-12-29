//! Which pictures are not here, and whose fault that is.

use std::time::{Duration, Instant};

use rig_core::slots::{Grid, Slot, Ticks};

use crate::origin::Traffic;

/// After more seconds without a picture the sender may have been off, or its clock was set. Then only those pictures
/// are lost that it says it has sent.
const OFF: u64 = 10;

/// When the clock moves so far at once, in 100 ns, it was set: 100 ms. dsync sets it by 200 ms or more.
const SET: u64 = 1_000_000;

/// For so long after the clock was set pictures from before can come, and at least so many are waited for: after a
/// pause of the network they come all at once.
const STILL: Duration = Duration::from_millis(300);
const PICTURES: u8 = 5;

/// Counts the pictures that should have been between those that came, whatever happens to the receiver.
#[derive(Debug, Default)]
struct Gaps {
    /// The slot of the last picture.
    last: Option<Slot>,
    steps: Steps,
    /// How many had come until then and nobody read them.
    unread: u64,
    /// So many of them were counted by the receivers before this one.
    before: u64,
    /// So many of them were in the gaps until now.
    used: u64,
    lost: u64,
}

impl Gaps {
    /// Another receiver counts from the beginning.
    fn begin(&mut self) {
        self.before = self.unread;
    }

    /// A picture of this slot came. So many came to this receiver until now and nobody read them. Gives how many did
    /// not come before it when that was for so long that they may not be lost.
    fn came(&mut self, slot: Slot, here: Moment, unread: u64, grid: Grid) -> u64 {
        let unread = self.before + unread;
        let last = self.last.replace(slot).unwrap_or(slot);
        let between = slot.0.saturating_sub(last.0 + 1);
        let came = between.min(unread.saturating_sub(self.used));
        let missing = between - self.steps.take(between - came, here, grid);
        // They are counted while the picture before them is kept, so they are for this gap or the next one.
        self.used = (self.used + came).max(self.unread);
        self.unread = unread;
        if missing > OFF * grid.rate() {
            return missing - came;
        }
        self.lost += missing - came;
        0
    }
}

/// The pictures of a sender that are not here.
#[derive(Debug, Default)]
pub(crate) struct Missing {
    gaps: Gaps,
    unsent: Unsent,
}

impl Missing {
    /// Another receiver counts from the beginning.
    pub fn begin(&mut self) {
        self.gaps.begin();
        self.unsent.begin();
    }

    /// A picture of this slot came, and so much has its receiver counted until now.
    pub fn came(&mut self, slot: Slot, here: Moment, now: &Traffic, grid: Grid) {
        let before = self.gaps.lost;
        let silent = self.gaps.came(slot, here, now.left_out, grid);
        let word = now.lost.zip(now.unsent);
        let word = word.map(|(on_way, left_out)| Word { on_way, left_out });
        // Its account begins with its first word, so it says something only of the time after that.
        let is_told = self.unsent.word.is_some() && word.is_some();
        self.unsent.came(self.gaps.lost - before, word);
        if is_told && silent > 0 {
            self.unsent.silent += silent;
            self.unsent.waited = 0;
        }
    }

    /// All of them, but for those that still wait for the word of the sender: nobody shall see them as lost on the
    /// way before that.
    pub fn lost(&self) -> u64 {
        self.gaps.lost - self.unsent.open + self.unsent.cut
    }

    /// Those of them that it sent while nothing came for more than ten seconds.
    pub fn cut(&self) -> u64 {
        self.unsent.cut
    }

    /// Those of them that the sender did not send. `None` when it has never said anything.
    pub fn unsent(&self) -> Option<u64> {
        self.unsent.count
    }
}

/// Counts those of the lost pictures that the sender did not send. It says how many it left out, but the slots that
/// a clock leaps over when it is set forwards are among them, and those are known only here ([`Steps`]). A picture is
/// the sender's own only by its word. Without one it is lost.
#[derive(Debug, Default)]
struct Unsent {
    /// Lost pictures that wait for a word of the sender. It comes behind the picture that ends the gap.
    open: u64,
    /// Those that did not come while it was silent for long. Only its word can say that they are lost.
    silent: u64,
    /// So many of them are lost: it has sent them.
    cut: u64,
    /// So many pictures came since the first of them was found, or since the last silence.
    waited: u8,
    /// What the sender has said to this receiver until now.
    word: Option<Word>,
    /// What of it is not found among the lost ones yet, and so many pictures came since it said something new.
    loose: Word,
    unused: u8,
    /// Nobody listened before the first picture of a receiver, and that is no fault of the sender.
    is_first: bool,
    /// `None` when the sender has never said anything.
    count: Option<u64>,
}

/// What a sender says of the pictures that did not come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Word {
    on_way: u64,
    left_out: u64,
}

/// For so many pictures the lost ones wait for it. A sender that has just started says nothing until it hears from
/// this receiver, which is once a second.
const WAITS: u8 = 40;

/// The same after a silence. The sender may say nothing more then until it hears from the receiver, which tells
/// something once a second, and the first of that can be lost too. After so many pictures its account begins anew.
const WAITS_LONG: u8 = 90;

/// For so many pictures a word waits for its gap. It is early when the pictures wait to be read here.
const EARLY: u8 = 4;

impl Unsent {
    /// Another receiver counts from the beginning.
    fn begin(&mut self) {
        *self = Self {
            is_first: true,
            cut: self.cut,
            count: self.count,
            ..Self::default()
        };
    }

    /// A picture came, and so many before it were lost.
    fn came(&mut self, lost: u64, word: Option<Word>) {
        let is_first = std::mem::take(&mut self.is_first);
        let before = std::mem::replace(&mut self.word, word);
        let Some(word) = word else {
            self.open = 0;
            self.silent = 0;
            self.loose = Word::default();
            return;
        };
        // What it says first is of pictures that are counted already.
        let before = before.unwrap_or(word);
        self.unused = if word == before { self.unused + 1 } else { 0 };
        self.loose.on_way += word.on_way.saturating_sub(before.on_way);
        self.loose.left_out += word.left_out.saturating_sub(before.left_out);

        let on_way = self.open.min(self.loose.on_way);
        let left_out = (self.open - on_way).min(self.loose.left_out);
        self.loose.on_way -= on_way;
        self.loose.left_out -= left_out;
        self.open -= on_way + left_out;
        *self.count.get_or_insert(0) += left_out;

        let on_way = self.silent.min(self.loose.on_way);
        let left_out = (self.silent - on_way).min(self.loose.left_out);
        self.loose.on_way -= on_way;
        self.loose.left_out -= left_out;
        self.silent -= on_way + left_out;
        self.cut += on_way;

        if self.unused >= EARLY {
            self.unused = 0;
            self.loose = Word::default();
        }
        self.waited = match self.open + self.silent {
            0 => 0,
            _ => self.waited + 1,
        };
        // The word may be of a gap and of the silence before it.
        let waits = match self.silent {
            0 => WAITS,
            _ => WAITS_LONG,
        };
        if self.waited >= waits {
            self.waited = 0;
            self.open = 0;
            self.silent = 0;
        }
        if !is_first {
            self.open += lost;
        }
    }
}

/// A time by the clock of this computer, in 100 ns, and by one that nobody sets.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Moment {
    clock: u64,
    steady: Instant,
}

impl Moment {
    pub fn now() -> Self {
        Self {
            clock: Ticks::now(),
            steady: Instant::now(),
        }
    }
}

/// The slots that are in no picture because the clocks were set forwards: those of the senders and of this computer
/// together, as dsync does it at night.
#[derive(Debug, Default)]
struct Steps {
    /// When the last picture was here.
    last: Option<Moment>,
    /// So many are not found between two pictures yet.
    open: u64,
    /// They are looked for until then, and in so many more pictures.
    until: Option<Instant>,
    pictures: u8,
}

impl Steps {
    /// How many of the slots between two pictures are such.
    fn take(&mut self, between: u64, here: Moment, grid: Grid) -> u64 {
        let last = self.last.replace(here).unwrap_or(here);
        let passed = here.steady.saturating_duration_since(last.steady);
        let passed = (passed.as_nanos() / 100) as u64;
        let step = here.clock.saturating_sub(last.clock + passed);
        if step >= SET {
            self.open = (step + grid.slot_length() / 2) / grid.slot_length();
            self.until = Some(here.steady + STILL);
            self.pictures = PICTURES;
        }
        if self.pictures == 0 && self.until.is_none_or(|until| here.steady > until) {
            return 0;
        }
        self.pictures = self.pictures.saturating_sub(1);
        let found = between.min(self.open);
        self.open -= found;
        found
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use super::*;

    fn grid() -> Grid {
        Grid::new(NonZeroU32::new(30).unwrap())
    }

    /// While nobody sets the clock.
    fn came(gaps: &mut Gaps, slot: u64, unread: u64) {
        let here = Moment {
            clock: 0,
            steady: Instant::now(),
        };
        gaps.came(Slot(slot), here, unread, grid());
    }

    /// Pictures of a sender whose clock is set together with the one of this computer.
    struct House {
        gaps: Gaps,
        begun: Instant,
        /// How far the clock was set until now, in 100 ns.
        set: u64,
    }

    impl House {
        fn new() -> Self {
            Self {
                gaps: Gaps::default(),
                begun: Instant::now(),
                set: 0,
            }
        }

        /// The picture that is due in this slot is here. `stamp` is what it says. Gives how many are lost then.
        fn came(&mut self, due: u64, stamp: u64, unread: u64) -> u64 {
            let since = grid().start_of(Slot(due));
            let here = Moment {
                clock: 1_000_000_000 + since + self.set,
                steady: self.begun + Duration::from_nanos(since * 100),
            };
            self.gaps.came(Slot(stamp), here, unread, grid());
            self.gaps.lost
        }
    }

    #[test]
    fn a_clock_that_is_set_forwards_takes_no_picture_away() {
        for (set, slots) in [(10_000_000, 30), (9_999_996, 30), (2_000_004, 6), (SET, 3)] {
            let mut house = House::new();
            assert_eq!([1, 2].map(|n| house.came(n, n, 0)), [0, 0]);
            house.set = set;
            // This one was on its way.
            assert_eq!(house.came(3, 3, 0), 0, "{set}");
            assert_eq!(house.came(4, 4 + slots, 0), 0, "{set}");
            assert_eq!(house.came(7, 7 + slots, 0), 2, "these never came");
            assert_eq!(house.came(100, 100 + slots, 0), 94, "nor did these");
        }
    }

    #[test]
    fn what_is_lost_while_the_clock_is_set_is_counted() {
        let mut house = House::new();
        house.came(1, 1, 0);
        house.set = 10_000_000;
        // One before the step and four after it. The first one is known only when the step is found.
        assert_eq!(house.came(3, 3, 0), 0);
        assert_eq!(house.came(8, 38, 0), 5);
        // A step and a pause in which seven of the nine came and nobody read them.
        house.set += 2_000_000;
        assert_eq!(house.came(18, 54, 7), 7);
    }

    #[test]
    fn what_the_clock_does_by_itself_is_no_step() {
        for set in [SET - 1, 1_000] {
            let mut house = House::new();
            house.came(1, 1, 0);
            house.set = set;
            assert_eq!(house.came(5, 5, 0), 3, "{set}");
        }
    }

    #[test]
    fn a_step_is_rounded_to_whole_slots() {
        for (set, slots) in [(1_160_000, 3), (1_170_000, 4)] {
            let mut house = House::new();
            house.came(1, 1, 0);
            house.set = set;
            assert_eq!(house.came(2, 12, 0), 10 - slots, "{set}");
        }
    }

    /// Nobody reads for 300 ms, and the pictures that are read then are from before the step.
    #[test]
    fn a_pause_while_the_clock_is_set_takes_no_picture_away() {
        let mut house = House::new();
        house.came(1, 1, 0);
        house.set = 10_000_000;
        assert_eq!([10, 11].map(|n| house.came(n, n, 8)), [0, 0]);
        assert_eq!(house.came(12, 42, 8), 0);
        assert_eq!(house.came(15, 45, 8), 2, "these never came");
    }

    /// The way stands still, and what it holds comes at once.
    #[test]
    fn many_pictures_from_before_the_step_can_come() {
        let mut house = House::new();
        house.came(1, 1, 0);
        house.set = 10_000_000;
        for stamp in 2..=10 {
            assert_eq!(house.came(10, stamp, 0), 0, "{stamp}");
        }
        assert_eq!(house.came(11, 41, 0), 0);
    }

    /// Then only this computer was set, and not the sender.
    #[test]
    fn a_step_is_forgotten_after_a_while() {
        for (last, lost) in [(10, 0), (11, 30)] {
            let mut house = House::new();
            house.came(1, 1, 0);
            house.set = 10_000_000;
            for n in 2..=last {
                assert_eq!(house.came(n, n, 0), 0);
            }
            let next = last + 1;
            assert_eq!(house.came(next, next + 30, 0), lost, "{next}");
        }
    }

    /// Nothing comes for longer than a step is remembered.
    #[test]
    fn a_step_is_not_forgotten_in_a_gap() {
        let mut house = House::new();
        house.came(1, 1, 0);
        house.set = 10_000_000;
        assert_eq!(house.came(2, 2, 0), 0);
        assert_eq!(house.came(40, 70, 0), 37);
    }

    #[test]
    fn a_moment_has_the_time_of_this_computer() {
        let before = Ticks::now();
        let clock = Moment::now().clock;
        assert!((before..=Ticks::now()).contains(&clock));
    }

    #[test]
    fn the_pictures_between_those_that_came_are_lost() {
        let mut gaps = Gaps::default();
        let mut lost = |slot, unread| {
            came(&mut gaps, slot, unread);
            gaps.lost
        };
        assert_eq!(
            lost(1_000_000, 0),
            0,
            "nobody knows when it was switched on"
        );
        assert_eq!([1_000_001, 1_000_003].map(|slot| lost(slot, 0)), [0, 1]);
        assert_eq!(lost(1_000_006, 1), 2, "one of the two came");
        assert_eq!(lost(1_000_008, 6), 2);
        // One slot twice, and a clock that was set back.
        assert_eq!([1_000_008, 1_000_000].map(|slot| lost(slot, 6)), [2, 2]);
        assert_eq!(lost(1_000_301, 6), 302, "ten seconds");
        assert_eq!(lost(1_000_603, 6), 302, "it was off");
        assert_eq!(lost(9_000_000, 6), 302, "its clock was set");
        assert_eq!(lost(9_000_002, 6), 303);
        gaps.begin();
        came(&mut gaps, 9_000_005, 1);
        assert_eq!(gaps.lost, 304, "another receiver, and one of the two came");
    }

    fn word(on_way: u64, left_out: u64) -> Option<Word> {
        Some(Word { on_way, left_out })
    }

    #[test]
    fn what_the_sender_did_not_send_is_told_from_what_was_lost_on_the_way() {
        let mut unsent = Unsent::default();
        // How many of the pictures lost before this one wait for a word, and how many were not sent until now.
        let mut came = |lost, word| {
            unsent.came(lost, word);
            (unsent.open, unsent.count)
        };
        assert_eq!(came(3, None), (0, None), "a sender that does not say it");
        assert_eq!(came(0, word(1, 2)), (0, Some(0)), "these were counted");
        assert_eq!(came(2, word(1, 2)), (2, Some(0)));
        assert_eq!(came(0, word(1, 4)), (0, Some(2)), "it did not send them");
        // The word is there together with the picture.
        assert_eq!(came(2, word(3, 4)), (2, Some(2)));
        assert_eq!(came(0, word(3, 4)), (0, Some(2)), "both were on their way");
        // Two gaps, one after the other.
        assert_eq!(came(3, word(3, 4)), (3, Some(2)));
        assert_eq!(came(4, word(4, 6)), (4, Some(4)), "one of the three was");
        assert_eq!(came(0, word(7, 7)), (0, Some(5)), "three of the four were");
        // Its clock leapt over thirty slots, and two pictures were lost there.
        assert_eq!(came(0, word(7, 37)), (0, Some(5)));
        assert_eq!(came(2, word(9, 67)), (2, Some(5)));
        assert_eq!(came(0, word(9, 67)), (0, Some(5)));
        assert_eq!(came(1, word(9, 67)), (1, Some(5)));
        assert_eq!(came(0, word(10, 67)), (0, Some(5)), "it says which it was");
        assert_eq!(came(2, None), (0, Some(5)), "it says nothing any more");
    }

    #[test]
    fn without_a_word_of_the_sender_a_picture_is_lost() {
        let mut unsent = Unsent::default();
        unsent.came(0, word(0, 0));
        // The sender has started anew, and its first word comes after more than a second.
        unsent.came(2, word(0, 0));
        for _ in 0..38 {
            unsent.came(0, word(0, 0));
            assert_eq!((unsent.open, unsent.count), (2, Some(0)));
        }
        unsent.came(0, word(0, 2));
        assert_eq!((unsent.open, unsent.count), (0, Some(2)));
        // There is none about this one, nor about the one after it.
        unsent.came(1, word(0, 2));
        for _ in 0..19 {
            unsent.came(0, word(0, 2));
        }
        unsent.came(1, word(0, 2));
        for left in (0..20).rev() {
            assert_eq!(unsent.open, 2, "{left}");
            unsent.came(0, word(0, 2));
            assert_eq!(unsent.open > 0, left > 0, "{left}");
        }
        assert_eq!(unsent.count, Some(2));
    }

    #[test]
    fn a_word_that_is_early_waits_for_its_gap() {
        for (pictures, not_sent) in [(3, 2), (4, 0)] {
            let mut unsent = Unsent::default();
            (0..300).for_each(|_| unsent.came(0, word(0, 0)));
            // The pictures before the gap are read only now.
            for _ in 0..pictures {
                unsent.came(0, word(0, 2));
            }
            unsent.came(2, word(0, 2));
            unsent.came(0, word(0, 2));
            assert_eq!(unsent.count, Some(not_sent), "{pictures}");
        }
    }

    #[test]
    fn what_it_said_before_it_fell_silent_is_not_used_later() {
        let mut unsent = Unsent::default();
        unsent.came(0, word(0, 0));
        unsent.came(1, word(0, 5));
        unsent.came(0, None);
        unsent.came(1, word(0, 5));
        unsent.came(0, word(1, 5));
        assert_eq!((unsent.open, unsent.count), (0, Some(0)));
    }

    /// The sender, whose word comes with the picture after the gap.
    #[test]
    fn a_picture_is_told_as_lost_only_when_the_sender_has_said_whose_it_is() {
        let mut missing = Missing::default();
        let mut came = |slot, on_way, unsent| {
            let now = Traffic {
                lost: Some(on_way),
                unsent: Some(unsent),
                ..Traffic::default()
            };
            let here = Moment {
                clock: 0,
                steady: Instant::now(),
            };
            missing.came(Slot(slot), here, &now, grid());
            (missing.lost(), missing.unsent.count)
        };
        assert_eq!(came(100, 0, 0), (0, Some(0)));
        assert_eq!(came(104, 0, 0), (0, Some(0)), "three are not here");
        assert_eq!(came(105, 1, 2), (3, Some(2)));
        assert_eq!(came(107, 1, 2), (3, Some(2)));
        // Another receiver does not know of that one, nor of those before its first picture.
        missing.begin();
        let mut came = |slot, unsent| {
            let now = Traffic {
                lost: Some(0),
                unsent: Some(unsent),
                ..Traffic::default()
            };
            let here = Moment {
                clock: 0,
                steady: Instant::now(),
            };
            missing.came(Slot(slot), here, &now, grid());
            (missing.lost(), missing.unsent.count)
        };
        assert_eq!(came(110, 0), (6, Some(2)));
        assert_eq!(came(112, 0), (6, Some(2)));
        assert_eq!(came(113, 1), (7, Some(3)));
    }

    /// What is lost of a sender of which `missing` pictures did not come, by what it says with each picture after that.
    fn lost_after(missing: u64, words: &[Option<(u64, u64)>]) -> Vec<u64> {
        let mut all = Missing::default();
        let mut slot = 100;
        let mut came = |slot, word: Option<(u64, u64)>| {
            let now = Traffic {
                lost: word.map(|it| it.0),
                unsent: word.map(|it| it.1),
                ..Traffic::default()
            };
            let here = Moment {
                clock: 0,
                steady: Instant::now(),
            };
            all.came(Slot(slot), here, &now, grid());
            all.lost()
        };
        came(slot, Some((4, 1)));
        slot += missing;
        let mut lost = |word: &Option<(u64, u64)>| {
            slot += 1;
            came(slot, *word)
        };
        words.iter().map(&mut lost).collect()
    }

    #[test]
    fn a_sender_that_was_silent_for_long_says_what_was_lost_on_the_way() {
        let (same, all) = (Some((4, 1)), Some((604, 1)));
        assert_eq!(lost_after(600, &[same, same, all, all]), [0, 0, 600, 600]);
        assert_eq!(lost_after(600, &[all, all, all]), [0, 600, 600], "at once");
        // It was off for a while, and the first ones that it sent were lost.
        assert_eq!(lost_after(600, &[same, Some((9, 596))]), [0, 5]);
        assert_eq!(
            lost_after(600, &[same, Some((4, 601)), Some((6, 601))]),
            [0; 3]
        );
        // More than did not come cannot be lost.
        assert_eq!(lost_after(600, &[same, Some((904, 1))]), [0, 600]);
        // Up to ten seconds nobody has to say it. That is only waited for.
        assert_eq!(lost_after(300, &[same; 41]).last(), Some(&300));
        assert_eq!(lost_after(301, &[same; 91]).last(), Some(&0));
    }

    /// The pictures of these slots, with what the sender has said until then. Gives how many are lost after each, and
    /// how many of them it did not send.
    fn counted(
        missing: &mut Missing,
        pictures: &[(u64, Option<(u64, u64)>)],
    ) -> Vec<(u64, Option<u64>)> {
        let mut came = |(slot, word): &(u64, Option<(u64, u64)>)| {
            let now = Traffic {
                lost: word.map(|it| it.0),
                unsent: word.map(|it| it.1),
                ..Traffic::default()
            };
            let here = Moment {
                clock: 0,
                steady: Instant::now(),
            };
            missing.came(Slot(*slot), here, &now, grid());
            (missing.lost(), missing.unsent.count)
        };
        pictures.iter().map(&mut came).collect()
    }

    #[test]
    fn what_a_sender_said_of_a_long_silence_is_not_used_for_the_next_gap() {
        // It did not run for most of the time, and says more than there were slots.
        let silence = [(100, Some((0, 0))), (701, Some((0, 0)))];
        let word = Some((5, 700));
        let mut missing = Missing::default();
        counted(&mut missing, &silence);
        let after = [(702, word), (705, word), (706, Some((5, 702)))];
        assert_eq!(
            counted(&mut missing, &after),
            [(5, Some(0)), (5, Some(0)), (7, Some(2))]
        );

        let mut missing = Missing::default();
        counted(&mut missing, &silence);
        let word = Some((5, 595));
        let after = [(702, word), (705, word), (706, word), (707, Some((7, 595)))];
        let expected = [(5, Some(0)), (5, Some(0)), (5, Some(0)), (7, Some(0))];
        assert_eq!(counted(&mut missing, &after), expected);
    }

    /// So many pictures one after another that end with this one, each with the same word.
    fn row(last: u64, pictures: u64, word: (u64, u64)) -> Vec<(u64, Option<(u64, u64)>)> {
        let first = last + 1 - pictures;
        (first..=last).map(|slot| (slot, Some(word))).collect()
    }

    /// A loose connector. The sender says nothing until it hears from the receiver again.
    #[test]
    fn a_word_that_comes_only_after_the_next_silence_is_of_both() {
        let mut missing = Missing::default();
        counted(&mut missing, &row(100, 1, (0, 0)));
        counted(&mut missing, &row(740, 40, (0, 0)));
        counted(&mut missing, &row(1430, 90, (0, 0)));
        let after = counted(&mut missing, &row(1431, 1, (1200, 0)));
        assert_eq!(after, [(1200, Some(0))]);
    }

    /// The sender was off for a while, and then its way was cut for less than ten seconds.
    #[test]
    fn a_gap_waits_as_long_as_the_silence_before_it() {
        let mut missing = Missing::default();
        counted(&mut missing, &row(100, 1, (0, 0)));
        counted(&mut missing, &row(710, 10, (0, 0)));
        counted(&mut missing, &row(1000, 80, (0, 0)));
        let after = counted(&mut missing, &row(1001, 1, (210, 600)));
        assert_eq!(after, [(210, Some(0))]);
    }

    #[test]
    fn a_sender_says_nothing_of_a_silence_before_its_first_word() {
        let mut missing = Missing::default();
        let mut pictures = vec![(100, None), (701, Some((0, 0)))];
        pictures.extend([(702, Some((0, 0))), (704, Some((1, 0)))]);
        pictures.extend(row(750, 46, (1, 0)));
        let after = counted(&mut missing, &pictures);
        assert_eq!(after.last(), Some(&(1, Some(0))));
    }

    #[test]
    fn what_was_sent_in_a_long_silence_stays_lost_for_the_next_receiver() {
        let mut missing = Missing::default();
        let word = Some((600, 0));
        let first = [(100, Some((0, 0))), (701, word), (702, word)];
        assert_eq!(counted(&mut missing, &first)[2], (600, Some(0)));
        missing.begin();
        // Nobody listened in this one, and these were lost later.
        let next = [(1303, Some((0, 0))), (1304, Some((9, 0)))];
        assert_eq!(counted(&mut missing, &next), [(600, Some(0)); 2]);
    }

    /// Nobody read some of the pictures. They were here.
    #[test]
    fn what_came_in_a_long_silence_is_not_lost() {
        let mut gaps = Gaps::default();
        came(&mut gaps, 100, 0);
        let here = Moment {
            clock: 0,
            steady: Instant::now(),
        };
        assert_eq!(gaps.came(Slot(701), here, 40, grid()), 560);
        assert_eq!(gaps.lost, 0);
    }

    #[test]
    fn a_sender_that_was_silent_for_long_was_off_when_it_says_nothing_else() {
        let (same, all) = (Some((4, 1)), Some((604, 1)));
        assert_eq!(
            lost_after(600, &[None, all, all]),
            [0; 3],
            "another account"
        );
        let later = Some((9, 1));
        assert_eq!(lost_after(600, &[None, same, later]), [0; 3]);
        for (words, lost) in [(90, 600), (91, 0)] {
            let mut words = vec![same; words];
            words.extend([all, all]);
            assert_eq!(
                lost_after(600, &words).last(),
                Some(&lost),
                "{}",
                words.len()
            );
        }
    }

    #[test]
    fn nobody_blames_the_sender_for_the_time_without_a_receiver() {
        let mut unsent = Unsent::default();
        for (lost, word) in [(0, word(0, 0)), (1, word(0, 7)), (5, word(0, 7))] {
            unsent.came(lost, word);
        }
        assert_eq!((unsent.open, unsent.count), (5, Some(1)));
        unsent.begin();
        unsent.came(8, word(0, 0));
        assert_eq!((unsent.open, unsent.count), (0, Some(1)));
        unsent.came(1, word(0, 0));
        unsent.came(0, word(0, 1));
        assert_eq!((unsent.open, unsent.count), (0, Some(2)));
    }

    #[test]
    fn what_came_before_the_receiver_was_made_anew_is_not_lost() {
        let mut gaps = Gaps::default();
        came(&mut gaps, 100, 0);
        came(&mut gaps, 101, 60);
        gaps.begin();
        came(&mut gaps, 175, 3);
        assert_eq!(gaps.lost, 73 - 63);
        came(&mut gaps, 177, 3);
        assert_eq!(gaps.lost, 11, "they are used up");
    }

    #[test]
    fn what_came_while_a_picture_was_kept_belongs_to_the_gap_after_it() {
        let mut gaps = Gaps::default();
        let mut lost = |slot, unread| {
            came(&mut gaps, slot, unread);
            gaps.lost
        };
        assert_eq!([lost(100, 0), lost(101, 5)], [0, 0]);
        assert_eq!(lost(109, 5), 2, "five of the seven");
        assert_eq!(lost(111, 5), 3, "they are used up");
        // Some were for slots that had a picture. They cover no gap that comes later.
        assert_eq!([lost(112, 9), lost(114, 9)], [3, 3]);
        assert_eq!(lost(116, 9), 4);
        // Some of them came before this picture and some after it.
        assert_eq!([lost(119, 12), lost(121, 12), lost(123, 12)], [4, 4, 5]);
    }
}
