//! Pauses in a source's sound, and who made them (vstack#51): the time between two frames'
//! arrivals here against the time between the sender's own stamps on them.
//!
//! An arrival is the moment the receive call gives the frame out, before vdisplay does anything
//! with it. One thread takes a source's pictures and its sound, so a frame that waited in the SDK
//! while that thread had no CPU counts as late on the way: the "way" is everything after the
//! sender's submit, the receive thread included. A missing frame leaves the same gap in the
//! stamps as a pause of the sender does. The SDK counts those it threw away because they were
//! taken too late, so their length is taken off the stamps' gap; it reports none lost on the
//! network, so the line names that possibility beside the sender's pause.

use crate::audio::underrun_log_due;
use crate::wall::stamp_ns;
use av_ndi::ndi::ReceivedAudio;
use std::cmp::Ordering;
use std::time::{Duration, Instant};

/// What a frame may be late beyond half its own length before that is a pause. Local streams of
/// 960, 1024 and 1600 samples stay within 1 ms of their length when they get the CPU; on an
/// overloaded machine they go past the limit, a real pause.
pub const JITTER: Duration = Duration::from_millis(10);

/// How much later than its length after the one before a frame may come.
fn may_be_late(frame: Duration) -> Duration {
    frame / 2 + JITTER
}

/// Where a pause came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The sender submitted the frame late, or a frame before it was lost on the network.
    Sender,
    /// The sender submitted it in time, or frames before it were thrown away here.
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
    /// The source's sound frames the SDK threw away between the two, because vdisplay took them
    /// too late.
    pub dropped: u32,
}

impl Pause {
    /// Each side is judged by what a frame may be late: the sender by its stamps, the way by
    /// what the arrivals lie further apart than those.
    pub fn cause(&self) -> Cause {
        let thrown_away = self.dropped > 0;
        let Some(sender) = self.sender else {
            return if thrown_away {
                Cause::Way
            } else {
                Cause::Unknown
            };
        };
        // each thrown-away frame is one frame's length of the stamps' gap
        let sender = sender.saturating_sub(self.frame.saturating_mul(self.dropped));
        let may_be_late = may_be_late(self.frame);
        let by_sender = sender > self.frame + may_be_late;
        let by_way = thrown_away || self.arrivals.saturating_sub(sender) > may_be_late;
        match (by_sender, by_way) {
            (true, true) => Cause::Both,
            (true, false) => Cause::Sender,
            (false, true) => Cause::Way,
            // neither alone makes a pause of it: the larger share does
            (false, false) => {
                let at_sender = sender.saturating_sub(self.frame);
                match at_sender.cmp(&self.arrivals.saturating_sub(sender)) {
                    Ordering::Greater => Cause::Sender,
                    Ordering::Less => Cause::Way,
                    Ordering::Equal => Cause::Both,
                }
            }
        }
    }
}

/// The last sound frame of a connected source.
#[derive(Debug, Default)]
pub struct Arrivals {
    last: Option<(Instant, Option<i64>, Duration)>,
    /// The SDK's count of thrown-away sound frames at the last frame.
    dropped: i64,
}

impl Arrivals {
    /// The frame `a` arrived `at`: the pause before it, if there was one. `dropped` is how many
    /// sound frames the SDK has thrown away so far (0.3 µs to read, so with every frame: the
    /// difference is this gap's own).
    pub fn note(&mut self, a: &ReceivedAudio, at: Instant, dropped: i64) -> Option<Pause> {
        let us = u64::from(a.samples_per_channel) * 1_000_000 / u64::from(a.sample_rate.max(1));
        let length = Duration::from_micros(us);
        let stamp = stamp_ns(a.timestamp_100ns);
        let dropped_before = std::mem::replace(&mut self.dropped, dropped);
        let (last_at, last_stamp, last_length) = self.last.replace((at, stamp, length))?;
        let arrivals = at.saturating_duration_since(last_at);
        let frame = length.max(last_length);
        if arrivals <= frame + may_be_late(frame) {
            return None;
        }
        Some(Pause {
            arrivals,
            sender: last_stamp
                .zip(stamp)
                .and_then(|(before, now)| u64::try_from(now - before).ok())
                .map(Duration::from_nanos),
            frame,
            dropped: u32::try_from(self.dropped - dropped_before).unwrap_or(0),
        })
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
    pub fn note(&mut self, p: Pause) {
        self.count += 1;
        if self.longest.is_none_or(|l| p.arrivals > l.arrivals) {
            self.longest = Some(p);
        }
    }

    /// The line to log at `now`, if there is something to log and a line is due.
    pub fn to_log(&mut self, now: Instant) -> Option<String> {
        if !underrun_log_due(self.logged, now) {
            return None;
        }
        let longest = self.longest.take()?;
        self.logged = Some(now);
        Some(pause_line(std::mem::take(&mut self.count), &longest))
    }
}

/// The log line for `count` pauses, `p` the longest of them.
pub fn pause_line(count: u64, p: &Pause) -> String {
    let sender = p
        .sender
        .map_or("unknown".to_string(), |s| format!("{} ms", s.as_millis()));
    let mut thrown_away = format!(
        "{} sound frame(s) were thrown away because vdisplay took them too late",
        p.dropped
    );
    if p.cause() == Cause::Both {
        thrown_away += ", and the sender's stamps pause for longer than those: the sender paused too, or a frame was lost on the way";
    }
    let follows = match p.cause() {
        _ if p.dropped > 0 => thrown_away.as_str(),
        Cause::Sender => {
            "the sender's stamps pause too: the sender paused, or a frame was lost on the way"
        }
        Cause::Way => {
            "the sender's stamps do not pause: the sound came late after the sender handed it to NDI (its machine, the way, or vdisplay)"
        }
        Cause::Both => {
            "the sender's stamps pause for a part of it: the sender paused or a frame was lost on the way, and the rest came late after the sender handed it to NDI (its machine, the way, or vdisplay)"
        }
        Cause::Unknown => {
            "whether the sender paused is unknown, a stamp is missing or they go backwards"
        }
    };
    format!(
        "audio: {count} pause(s) in the sound since the last such line, the longest: {} ms between two arrivals, {sender} between the sender's stamps (a frame is {} ms): {follows}",
        p.arrivals.as_millis(),
        p.frame.as_millis()
    )
}

#[cfg(test)]
#[path = "sound_pause_tests.rs"]
mod tests;
