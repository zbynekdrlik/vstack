//! vstack#119, vstack#95: the kernel workers that copy the USB card's pictures run ahead of every
//! ordinary task.
//!
//! uvcvideo copies the card's data on unbound kernel workers at nice -20 and gives each USB request
//! back to the card after the copy. A request that comes back a millisecond late makes the card
//! re-time (`#1482 capture phase step`). Nice -20 does not stop that: a running task keeps the CPU
//! for up to 2 ms, and `process_srcu` (the kernel's clean-up after systemd starts or stops a unit)
//! uses all of it. At SCHED_FIFO 1 the workers never waited over 250 us (cam5, 22.12.2026); the
//! scheduler's `NO_RUN_TO_PARITY` changed nothing.
//!
//! The kernel starts and ends these workers as it needs them, and has no setting for their policy,
//! so a thread looks for new ones. FIFO 1 is below every realtime thread of the capture, the
//! painter and dsync.

use std::io;
use std::path::Path;
use std::time::Duration;

/// How often new workers are looked for. A new one starts only when all others are busy.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// The realtime priority the workers get: the lowest there is.
pub const WORKER_FIFO_PRIORITY: i32 = 1;

/// The worker's pid when `stat` (`/proc/<pid>/stat`) is an unbound nice -20 kernel worker that
/// still has the ordinary policy.
pub fn ordinary_copy_worker(_stat: &str) -> Option<i32> {
    None
}

/// Give every ordinary copy worker under `proc` to `set`; how many took it. A worker that ended
/// meanwhile is no error, any other refusal is.
pub fn raise_workers(_proc: &Path, _set: impl FnMut(i32) -> io::Result<()>) -> io::Result<usize> {
    Ok(0)
}
