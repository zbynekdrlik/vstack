use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// After a longer time the trouble of a page is a new one. A card can take half a second to fail, and all pages
/// take turns.
const ANOTHER: Duration = Duration::from_secs(5);

/// The pages whose pictures cannot be passed on, with the first and the last time in a row.
#[derive(Default)]
pub struct Stuck(BTreeMap<String, (Instant, Instant)>);

impl Stuck {
    /// A picture was passed on.
    pub fn works(&mut self, name: &str) {
        self.0.remove(name);
    }

    /// A picture was not passed on. Gives for how long that is so, and nothing for the first one.
    pub fn fails(&mut self, name: &str, now: Instant) -> Option<Duration> {
        let row = self.0.get_mut(name);
        let Some((first, last)) = row.filter(|(_, last)| now - *last < ANOTHER) else {
            self.0.insert(name.to_owned(), (now, now));
            return None;
        };
        *last = now;
        Some(now - *first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_failures_in_a_row_count() {
        let (page, other) = ("bible", "ableset");
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let ms = |ms| Some(Duration::from_millis(ms));
        let mut stuck = Stuck::default();
        assert_eq!(stuck.fails(page, at(0)), None);
        // Each failure can take half a second, and every page has its turn.
        assert_eq!(stuck.fails(page, at(4_999)), ms(4_999));
        assert_eq!(stuck.fails(other, at(6_000)), None);
        assert_eq!(stuck.fails(page, at(9_998)), ms(9_998));
        // So long it was not asked for anything, for example because the page was closed.
        assert_eq!(stuck.fails(page, at(14_998)), None);
        assert_eq!(stuck.fails(page, at(15_000)), ms(2));
        stuck.works(page);
        assert_eq!(stuck.fails(page, at(15_100)), None);
        assert_eq!(stuck.fails(other, at(10_999)), ms(4_999));
    }
}
