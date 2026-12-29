use std::collections::VecDeque;

use rig_core::slots::Slot;

/// How the pictures of a source come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Ok,
    /// They come, but too late for their place on the grid.
    Late,
    /// They came and stopped.
    Lost,
    /// None has come yet.
    Off,
}

/// What happened to the pictures of one source since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Slots that showed a new picture.
    pub new: u64,
    /// Slots that had to show the last picture again.
    pub repeated: u64,
    /// Pictures that were never shown: they came after their turn, or another took their place.
    pub dropped: u64,
    /// Those of them whose slot has got a newer one: the sender sends more than the program takes.
    pub surplus: u64,
    /// Pictures whose stamp was far from our clock.
    pub off_clock: u64,
}

/// The pictures of one source, put on the grid. It answers which of them belongs to a slot, and
/// repeats the last one when that has not come. `P` is a decoded picture or a handle of it; the
/// track lets go of it as soon as no slot can need it.
#[derive(Debug)]
pub struct Track<P> {
    rate: u64,
    /// Pictures that wait for their slot, the oldest first.
    waiting: VecDeque<(Slot, P)>,
    shown: Option<(Slot, P)>,
    /// The slot asked for last.
    wanted: Option<Slot>,
    /// Pictures that came after our clock was set back, until a slot of the new time is asked for.
    new_time: Vec<(Slot, P)>,
    /// One of the old time was asked for since the first of them came.
    is_asked: bool,
    /// So many slots it was set back, and so many slots more a picture may come with a stamp from before.
    step: u64,
    old_time: u64,
    /// Slots since the last new picture.
    silent: u64,
    /// The last slots, one bit each, the newest lowest: whether it missed its own picture.
    misses: u64,
    late: bool,
    /// A picture off our clock came since the last slot.
    off_clock: bool,
    /// The last picture was older than the one on air.
    older: bool,
    counts: Counts,
}

/// The most slots in a second: there is one bit for each.
pub(crate) const MOST: u64 = 64;

impl<P> Track<P> {
    /// `rate` is the number of slots in a second.
    ///
    /// # Panics
    ///
    /// When it is 0 or more than 64.
    pub fn new(rate: u64) -> Self {
        assert!((1..=MOST).contains(&rate), "{rate} slots in a second");
        Self {
            rate,
            waiting: VecDeque::new(),
            shown: None,
            wanted: None,
            new_time: Vec::new(),
            is_asked: false,
            step: 0,
            old_time: 0,
            silent: 0,
            misses: 0,
            late: false,
            off_clock: false,
            older: false,
            counts: Counts::default(),
        }
    }

    /// Takes a picture captured in `slot`, at the time when the slot `now` lasts.
    pub fn put(&mut self, slot: Slot, now: Slot, picture: P) {
        let oldest = now.back(self.rate);
        let is_at = |slot: Slot| slot <= now.next() && slot >= oldest;
        // A slot is asked for when it has begun, or a moment before that. So our clock was set back since then. That is
        // seen when it was by more slots than the program is behind it, and one: dsync's 200 ms up to 120 ms.
        let before = self.wanted.filter(|wanted| now.next() < *wanted);
        if before.is_some() && is_at(slot) {
            self.new_time.push((slot, picture));
            return;
        }
        if before.is_none() {
            // It goes on by the time that it had, or the program stood still for longer than the step.
            self.settle();
        }
        let is_waited_for = before.is_some_and(|last| slot.0.abs_diff(last.0) <= self.rate);
        let moved = slot.back(self.step);
        let slot = if is_at(slot) || is_waited_for {
            slot
        } else if self.old_time > 0 && is_at(moved) {
            moved
        } else {
            // Without a common clock no place on the grid is right. A picture in the wrong place is
            // still better than none, so it goes on at the next slot.
            self.counts.off_clock += 1;
            self.off_clock = true;
            self.wanted.map_or(now, Slot::next)
        };
        let older = self.shown.as_ref().is_some_and(|(shown, _)| slot <= *shown);
        let again = std::mem::replace(&mut self.older, older);
        if older && !again {
            self.counts.dropped += 1;
            return;
        }
        if older {
            // One can be a straggler. Two in a row mean that the clock of the sender was set back.
            self.set_back(slot);
        }
        self.line_up(slot, picture);
    }

    /// What came by the new time gets its places as it says.
    fn settle(&mut self) {
        self.is_asked = false;
        for (slot, picture) in std::mem::take(&mut self.new_time) {
            self.line_up(slot, picture);
        }
    }

    fn line_up(&mut self, slot: Slot, picture: P) {
        let at = self.waiting.partition_point(|(s, _)| *s < slot);
        match self.waiting.get_mut(at) {
            Some(same) if same.0 == slot => {
                same.1 = picture;
                self.counts.dropped += 1;
                self.counts.surplus += 1;
            }
            _ => self.waiting.insert(at, (slot, picture)),
        }
    }

    /// The picture for the slot `wanted`: its own, or the last one before it. None until the first
    /// picture comes.
    pub fn take(&mut self, wanted: Slot) -> Option<&P> {
        self.old_time = self.old_time.saturating_sub(1);
        if let Some(last) = self.wanted.filter(|last| wanted < *last) {
            // One slot has passed, unless the program stood still just then. Some pictures miss their turn in that case.
            self.follow(last.next().0 - wanted.0);
        } else if std::mem::replace(&mut self.is_asked, !self.new_time.is_empty()) {
            // Its wait may have begun by the old time, but only once.
            self.settle();
        }
        self.wanted = Some(wanted);
        let due = self.waiting.partition_point(|(s, _)| *s <= wanted);
        let newest = self.waiting.drain(..due).next_back();
        self.counts.dropped += due.saturating_sub(1) as u64;
        let off_clock = std::mem::take(&mut self.off_clock);
        if let Some(new) = newest {
            if self.shown.is_none() || self.is_lost() {
                // What was before the break says nothing about the sender now.
                self.misses = 0;
                self.late = false;
            }
            self.silent = 0;
            self.counts.new += 1;
            self.note(new.0 != wanted || off_clock);
            self.shown = Some(new);
        } else if self.shown.is_some() {
            self.silent += 1;
            self.counts.repeated += 1;
            self.note(true);
        }
        self.shown.as_ref().map(|(_, picture)| picture)
    }

    pub fn signal(&self) -> Signal {
        match () {
            () if self.shown.is_none() => Signal::Off,
            () if self.is_lost() => Signal::Lost,
            () if self.late => Signal::Late,
            () => Signal::Ok,
        }
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    /// The slots asked for since the last new picture.
    pub fn silence(&self) -> u64 {
        self.silent
    }

    /// Half a second without a new picture.
    fn is_lost(&self) -> bool {
        self.silent >= self.rate.div_ceil(2)
    }

    /// One missed slot is no news. A tenth of a second within one second is, until a whole second
    /// is clean.
    fn note(&mut self, missed: bool) {
        let second = u64::MAX >> (64 - self.rate);
        self.misses = ((self.misses << 1) + u64::from(missed)) & second;
        let missed = u64::from(self.misses.count_ones());
        self.late = missed >= self.rate.div_ceil(10) || (self.late && missed > 0);
    }

    /// Our clock was set back by so many slots, and those of the senders with it. Every picture keeps its turn.
    fn follow(&mut self, step: u64) {
        let old = self.waiting.iter_mut().chain(&mut self.shown);
        old.for_each(|(slot, _)| *slot = slot.back(step));
        self.settle();
        self.step = step;
        self.old_time = self.rate.div_ceil(3);
    }

    /// The clock of the sender was set back, and the next picture belongs to `next`. The places given by the old
    /// time mean nothing now; the picture on air stays.
    fn set_back(&mut self, next: Slot) {
        self.counts.dropped += self.waiting.len() as u64;
        self.waiting.clear();
        if let Some((slot, _)) = &mut self.shown {
            *slot = next.back(1);
        }
    }
}
