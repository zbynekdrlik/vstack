use std::collections::VecDeque;
use std::time::Duration;

/// So many are kept when nobody asks for them: those of an hour at 30 pictures a second.
const MOST: usize = 108_000;

/// How old the pictures were when they were ready. Two readers ask for them, each at its own time.
#[derive(Debug, Default)]
pub(crate) struct Ages {
    all: VecDeque<Duration>,
    /// The longest of them since somebody asked for it.
    oldest: Option<Duration>,
}

impl Ages {
    pub fn push(&mut self, age: Duration) {
        if self.all.len() == MOST {
            self.all.pop_front();
        }
        self.all.push_back(age);
        self.oldest = self.oldest.max(Some(age));
    }

    pub fn take(&mut self) -> Vec<Duration> {
        std::mem::take(&mut self.all).into()
    }

    pub fn take_oldest(&mut self) -> Option<Duration> {
        self.oldest.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_reader_gets_what_came_since_it_asked_the_last_time() {
        let ms = Duration::from_millis;
        let mut ages = Ages::default();
        assert_eq!((ages.take(), ages.take_oldest()), (vec![], None));
        for age in [20, 50, 30] {
            ages.push(ms(age));
        }
        assert_eq!(ages.take(), [20, 50, 30].map(ms));
        ages.push(ms(10));
        assert_eq!(
            ages.take_oldest(),
            Some(ms(50)),
            "the other one has taken it"
        );
        assert_eq!(ages.take_oldest(), None);
        assert_eq!(ages.take(), [ms(10)]);
    }

    #[test]
    fn those_that_nobody_asks_for_do_not_grow_for_ever() {
        let mut ages = Ages::default();
        for age in 0..MOST as u64 + 2 {
            ages.push(Duration::from_nanos(age));
        }
        let kept = ages.take();
        assert_eq!(kept.len(), MOST);
        assert_eq!(kept[0], Duration::from_nanos(2), "the newest ones stay");
    }
}
