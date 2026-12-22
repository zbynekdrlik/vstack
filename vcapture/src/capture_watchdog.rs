//! The capture's own watchdog: the #945 wedge (the blocking dequeue never returned) and the #944
//! emit freeze (it returns, no good frame goes out), polled on a thread the capture cannot block.
//! Either ends the process, and systemd starts it against a fresh open of the device.
//!
//! vstack#134: it belongs to one run of the capture side. A camera switched off delivers no frame
//! either, and that must restart nothing: [`watch`] ends with its run and never judges after.

use crate::capture_wedge::{
    capture_wedge_message, evaluate_wedge, WedgeVerdict, CAPTURE_WEDGE_EXIT_CODE,
    CAPTURE_WEDGE_THRESHOLD_S,
};
use crate::emit_freeze::{
    emit_freeze_trip_message, EmitFreezeTrip, EmitLiveness, EMIT_FREEZE_EXIT_CODE,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// How often the watchdog looks: well inside both limits.
pub const POLL: Duration = Duration::from_secs(5);

/// What it found, with the seconds since the dequeue last returned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Trip {
    Wedged(f64),
    EmitFrozen(EmitFreezeTrip, f64),
}

impl Trip {
    pub fn exit_code(&self) -> i32 {
        match self {
            Trip::Wedged(_) => CAPTURE_WEDGE_EXIT_CODE,
            Trip::EmitFrozen(..) => EMIT_FREEZE_EXIT_CODE,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Trip::Wedged(s) => capture_wedge_message(*s, CAPTURE_WEDGE_THRESHOLD_S),
            Trip::EmitFrozen(trip, s) => emit_freeze_trip_message(*trip, *s),
        }
    }
}

/// One look at `now_ns`: the wedge first, so a frozen output is only told while the dequeue
/// returns. Both heartbeats count ns since the run's start.
pub fn judge(now_ns: u64, last_progress_ns: u64, emit: &EmitLiveness) -> Option<Trip> {
    let since_progress = now_ns.saturating_sub(last_progress_ns) as f64 / 1e9;
    if evaluate_wedge(since_progress, CAPTURE_WEDGE_THRESHOLD_S) == WedgeVerdict::Wedged {
        return Some(Trip::Wedged(since_progress));
    }
    emit.check(now_ns, since_progress)
        .map(|trip| Trip::EmitFrozen(trip, since_progress))
}

/// Look every `poll` while `running`: the first trip, or `None` once the run ended (unpark the
/// thread to have it look at once).
pub fn watch(
    running: &AtomicBool,
    poll: Duration,
    now_ns: impl Fn() -> u64,
    last_progress_ns: &AtomicU64,
    emit: &EmitLiveness,
) -> Option<Trip> {
    while running.load(Ordering::Relaxed) {
        std::thread::park_timeout(poll);
        if !running.load(Ordering::Relaxed) {
            break; // the run is stopping: no frame is no fault
        }
        let trip = judge(now_ns(), last_progress_ns.load(Ordering::Relaxed), emit);
        if trip.is_some() {
            return trip;
        }
    }
    None
}
