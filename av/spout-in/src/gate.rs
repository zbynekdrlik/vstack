//! When to stop waiting for the lock of a sender's pictures (wall-bridge#20).
//!
//! If a reader dies while it holds the lock, the lock is abandoned. The next waiter gets it
//! with `WAIT_ABANDONED`. When that waiter is Arena and it never releases the lock, every
//! other reader's wait times out forever. This happened on 13.11.2026, and the wall stayed
//! black. After `STUCK_MS` of nothing but timeouts, the reader copies without the lock. A
//! rare torn picture is better than a black wall. Meanwhile it keeps trying the lock
//! without waiting, and goes back to locking once it gets it.

/// Timeouts only, for this long: read without the lock.
pub const STUCK_MS: u64 = 1000;

#[derive(Debug, Default, Clone)]
pub struct LockGate {
    /// Start of the current run of timeouts.
    stuck_since: Option<u64>,
    /// The last timeout: a gap of STUCK_MS without one ends the run (no probes meanwhile is
    /// not a stuck lock).
    last_timeout: Option<u64>,
}

impl LockGate {
    /// The lock was obtained.
    pub fn on_locked(&mut self) {
        self.stuck_since = None;
        self.last_timeout = None;
    }

    /// The wait for the lock timed out at `now_ms`.
    pub fn on_timeout(&mut self, now_ms: u64) {
        if self
            .last_timeout
            .is_some_and(|l| now_ms.saturating_sub(l) >= STUCK_MS)
        {
            self.stuck_since = None;
        }
        self.stuck_since.get_or_insert(now_ms);
        self.last_timeout = Some(now_ms);
    }

    /// Read without the lock now?
    pub fn bypass(&self, now_ms: u64) -> bool {
        self.stuck_since
            .is_some_and(|s| now_ms.saturating_sub(s) >= STUCK_MS)
    }

    /// How long to wait for the lock: `max_ms` normally, 0 while bypassing.
    pub fn wait_ms(&self, max_ms: u32, now_ms: u64) -> u32 {
        if self.bypass(now_ms) { 0 } else { max_ms }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_gate_waits_for_the_lock() {
        let g = LockGate::default();
        assert!(!g.bypass(0));
        assert_eq!(g.wait_ms(2, 0), 2);
    }

    #[test]
    fn short_timeouts_do_not_bypass() {
        let mut g = LockGate::default();
        g.on_timeout(1000);
        assert!(!g.bypass(1000 + STUCK_MS - 1));
        g.on_locked();
        g.on_timeout(5000);
        assert!(
            !g.bypass(5000 + STUCK_MS - 1),
            "the stuck time restarts after a lock"
        );
    }

    #[test]
    fn a_lock_stuck_for_stuck_ms_is_bypassed() {
        // 13.11. 04:30Z: an abandoned SpoutAccessMutex stayed owned by Arena; every wait timed
        // out and the wall stayed black. After STUCK_MS of timeouts only, read without it.
        let mut g = LockGate::default();
        g.on_timeout(1000);
        g.on_timeout(1500);
        assert!(g.bypass(1000 + STUCK_MS));
        // While bypassing, only try the lock without waiting.
        assert_eq!(g.wait_ms(2, 1000 + STUCK_MS), 0);
    }

    #[test]
    fn getting_the_lock_again_ends_the_bypass() {
        let mut g = LockGate::default();
        g.on_timeout(0);
        assert!(g.bypass(STUCK_MS));
        g.on_locked();
        assert!(!g.bypass(STUCK_MS + 10_000));
        assert_eq!(g.wait_ms(2, STUCK_MS + 10_000), 2);
    }

    #[test]
    fn stuck_ms_is_one_second() {
        assert_eq!(STUCK_MS, 1000);
    }

    #[test]
    fn timeouts_far_apart_are_not_a_stuck_lock() {
        // One timeout, then no probes for minutes (display re-acquire), then one ordinary timeout:
        // that is not 1 s of nothing but timeouts (review of PR #21).
        let mut g = LockGate::default();
        g.on_timeout(1000);
        g.on_timeout(1000 + 120_000);
        assert!(!g.bypass(1000 + 120_000));
        assert!(g.bypass(1000 + 120_000 + STUCK_MS));
    }
}
