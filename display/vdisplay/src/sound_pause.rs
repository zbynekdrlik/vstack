//! Pauses in a source's sound, and who made them (vstack#51): the time between two frames'
//! arrivals here against the time between the sender's own stamps on them.
//!
//! An arrival is the moment the receive call gives the frame out, before vdisplay does anything
//! with it. One thread takes a source's pictures and its sound, so a frame that waited in the SDK
//! while that thread had no CPU counts as late on the way: the "way" is everything after the
//! sender's submit, the receive thread included. A frame lost on the way leaves the same gap in
//! the stamps as a pause of the sender does, and reads as one.

use crate::audio::underrun_log_due;
use crate::wall::stamp_ns;
use av_ndi::ndi::ReceivedAudio;
use std::time::{Duration, Instant};

/// What a frame may be late beyond its own length before that is a pause.
pub const JITTER: Duration = Duration::from_millis(10);

/// Where a pause came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The sender submitted the frame late.
    Sender,
    /// The sender submitted it in time.
    Way,
    /// A part of it each.
    Both,
    /// A stamp is missing, or they go backwards.
    Unknown,
}

/// A sound frame that came late after its predecessor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    /// Between the two arrivals.
    pub arrivals: Duration,
    /// Between the sender's two stamps; `None` when that is unknown.
    pub sender: Option<Duration>,
    /// The longer of the two frames: what lies between two arrivals without a pause.
    pub frame: Duration,
}

impl Pause {
    pub fn cause(&self) -> Cause {
        Cause::Unknown
    }
}

/// The last sound frame of a connected source.
#[derive(Debug, Default)]
pub struct Arrivals {
    last: Option<(Instant, Option<i64>, Duration)>,
}

impl Arrivals {
    /// The frame `a` arrived `at`: the pause before it, if there was one.
    pub fn note(&mut self, _a: &ReceivedAudio, _at: Instant) -> Option<Pause> {
        None
    }
}

/// The pauses not logged yet: at most one line per [`crate::audio::UNDERRUN_LOG_EVERY`], as the
/// underruns, with the longest pause since the line before and how many there were.
#[derive(Debug, Default)]
pub struct PauseLog {
    logged: Option<Instant>,
    longest: Option<Pause>,
    count: u64,
}

impl PauseLog {
    pub fn note(&mut self, _p: Pause) {}

    /// The line to log at `now`, if there is something to log and a line is due.
    pub fn to_log(&mut self, _now: Instant) -> Option<String> {
        None
    }
}

/// The log line for `count` pauses, `p` the longest of them.
pub fn pause_line(_count: u64, _p: &Pause) -> String {
    String::new()
}

#[cfg(test)]
#[path = "sound_pause_tests.rs"]
mod tests;
