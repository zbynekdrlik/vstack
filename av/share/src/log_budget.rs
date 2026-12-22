//! How often the socket's thread may write to the journal. A reader that connects in a tight loop
//! must not fill it: the writer logs through the same stdout lock and would wait there. A copy of
//! `av/tap/src/log_budget.rs`, which is private to its crate.

use std::time::{Duration, Instant};

/// Lines that may come at once (a reader that attaches, leaves and is back).
const BURST: u32 = 6;
/// Then one more each time this has passed.
const EVERY: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(crate) struct LogBudget {
    left: u32,
    /// The budget grows from here.
    since: Instant,
    dropped: u64,
}

impl LogBudget {
    pub fn new(now: Instant) -> Self {
        Self {
            left: BURST,
            since: now,
            dropped: 0,
        }
    }

    /// Ask for one line: the number of lines refused since the last one, `None` = refused.
    pub fn take(&mut self, now: Instant) -> Option<u64> {
        let steps = now.saturating_duration_since(self.since).as_secs() / EVERY.as_secs();
        if steps > 0 {
            let grown = u64::from(self.left).saturating_add(steps);
            self.left = grown.min(u64::from(BURST)) as u32;
            self.since = now;
        }
        if self.left == 0 {
            self.dropped += 1;
            return None;
        }
        self.left -= 1;
        Some(std::mem::take(&mut self.dropped))
    }
}

#[cfg(test)]
#[path = "log_budget_tests.rs"]
mod tests;
