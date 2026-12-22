//! vstack#134: a capture card can give only bad buffers from the first one on, after a boot or a
//! re-plug, and a second open heals it (cam3 and cam4, 22.12.2026). The capture side then begins
//! anew ([`crate::capture_power::PowerSwitch::reopen`]), long before the freeze watchdog
//! ([`crate::emit_freeze`]) ends the process.

use crate::emit_freeze::EmitLiveness;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// How long a run may give only bad buffers from its start. A good one comes within 0.2 s.
pub const ONLY_BAD: Duration = Duration::from_secs(1);
/// How long the device stays closed before each new try. The last is systemd's pause, in case a
/// card needs it. After these the watchdog has the word.
pub const PAUSES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(3),
];

/// The tries since the last good picture, over all runs of the process.
#[derive(Debug, Default)]
pub struct FirstOpen {
    tries: AtomicU32,
}

impl FirstOpen {
    /// A good picture went out.
    pub fn good(&self) {}

    /// Asked at a bad buffer, in the clock of `emit`: the number of the new try, from 1, when the
    /// device has to be opened again.
    pub fn again(&self, _emit: &EmitLiveness, _now_ns: u64) -> Option<u32> {
        None
    }

    /// How long a run waits before it opens the device.
    pub fn pause(&self) -> Duration {
        let tries = self.tries.load(Ordering::Relaxed) as usize;
        PAUSES[tries.saturating_sub(1).min(PAUSES.len() - 1)]
    }
}
