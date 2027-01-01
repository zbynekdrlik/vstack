//! When a sender's texture that could not be opened is tried again.
//!
//! Each attempt can cost memory on the card that never comes back (wall-bridge#34), and a program that
//! draws on another card never gets one that can be opened. So every attempt waits twice as long as the
//! one before. When the sender makes a new texture, that one is tried at once.

use std::time::{Duration, Instant};

const FIRST: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(600);

/// The texture that was refused last.
#[derive(Debug, Default)]
pub struct Refusal(Option<(u32, Instant, Duration)>);

impl Refusal {
    /// Whether this texture may be tried now.
    pub fn is_over(&self, handle: u32, now: Instant) -> bool {
        self.0
            .is_none_or(|(of, until, _)| of != handle || now >= until)
    }

    /// It could not be opened.
    pub fn again(&mut self, handle: u32, now: Instant) {
        let before = self.0.filter(|(of, ..)| *of == handle);
        let wait = before.map_or(FIRST, |(.., wait)| LONGEST.min(wait * 2));
        self.0 = Some((handle, now + wait, wait));
    }

    /// It was opened.
    pub fn end(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_attempt_waits_twice_as_long_but_never_more_than_ten_minutes() {
        let mut refusal = Refusal::default();
        let mut now = Instant::now();
        assert!(refusal.is_over(7, now));
        let second = Duration::from_secs(1);
        for wait in [1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 600, 600] {
            refusal.again(7, now);
            now += second * wait - Duration::from_millis(1);
            assert!(!refusal.is_over(7, now), "{wait}");
            now += Duration::from_millis(1);
            assert!(refusal.is_over(7, now), "{wait}");
        }
    }

    #[test]
    fn a_new_texture_is_tried_at_once_and_begins_anew() {
        let mut refusal = Refusal::default();
        let now = Instant::now();
        refusal.again(7, now);
        refusal.again(7, now);
        assert!(refusal.is_over(8, now) && !refusal.is_over(7, now));
        refusal.again(8, now);
        let second = Duration::from_secs(1);
        assert!(!refusal.is_over(8, now) && refusal.is_over(8, now + second));
        refusal.end();
        assert!(refusal.is_over(8, now));
    }
}
