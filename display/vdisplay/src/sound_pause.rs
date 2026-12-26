//! Pauses in a source's sound and pictures, and who made them (vstack#51): the time between two frames'
//! arrivals here against the time between the sender's own stamps on them.
//!
//! An arrival is the moment the receive call gives the frame out, before vdisplay does anything
//! with it. One thread takes a source's pictures and its sound, so a frame that waited in the library
//! while that thread had no CPU counts as late on the way: the "way" is everything after the
//! sender's submit, the receive thread included. A missing frame leaves the same gap in the
//! stamps as a pause of the sender does. The library counts those it threw away because they were
//! taken too late, so their length is taken off the stamps' gap; it reports none lost on the
//! network, so the line names that possibility beside the sender's pause.

use crate::audio::underrun_log_due;
use crate::wall::stamp_ns;
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// What a frame may be late beyond half its own length before that is a pause. Local streams of
/// 960, 1024 and 1600 samples stay within 1 ms of their length when they get the CPU; on an
/// overloaded machine they go past the limit, a real pause.
pub const JITTER: Duration = Duration::from_millis(10);

/// The picture steps a source's real rate is read from.
const RECENT_STEPS: usize = 8;

/// The pauses of a period whose stamps the line names.
const NAMED_PAUSES: usize = 5;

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

/// What the frames are: a sender that hands both to NDI in one call loses both when it pauses or
/// the connection loses a stretch, and one alone when that one is lost after the call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Sound,
    Pictures,
}

/// How long a sound frame of `samples` at `rate` lasts.
pub fn sound_length(samples: u32, rate: u32) -> Duration {
    Duration::from_micros(u64::from(samples) * 1_000_000 / u64::from(rate.max(1)))
}

/// How long a source's pictures last: it may name 60 a second and send 25, so the shortest of its
/// last steps counts when that is longer. One pause does not raise it.
#[derive(Debug, Default)]
pub struct PictureLength {
    last: Option<i64>,
    steps: VecDeque<Duration>,
}

impl PictureLength {
    /// The length of the picture with this timestamp, `named` by the source's frame rate; `None`
    /// while neither says.
    pub fn of(&mut self, named: Duration, timestamp_100ns: i64) -> Option<Duration> {
        let stamp = stamp_ns(timestamp_100ns);
        let before = std::mem::replace(&mut self.last, stamp);
        let step = before.zip(stamp).map(|(before, now)| now - before);
        if let Some(step) = step.and_then(|s| u64::try_from(s).ok()) {
            self.steps.truncate(RECENT_STEPS - 1);
            self.steps.push_front(Duration::from_nanos(step));
        }
        let shortest = self.steps.iter().min().copied().unwrap_or_default();
        Some(named.max(shortest)).filter(|l| !l.is_zero())
    }
}

/// A frame that came late after its predecessor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pause {
    /// Between the two arrivals.
    pub arrivals: Duration,
    /// Between the sender's two stamps; `None` when that is unknown.
    pub sender: Option<Duration>,
    /// The sender's stamp on the later one (ns since 1970).
    pub stamp: Option<i64>,
    /// The longer of the two frames: what lies between two arrivals without a pause.
    pub frame: Duration,
    /// The source's frames of this kind the library threw away between the two, because vdisplay took them
    /// too late.
    pub dropped: u32,
}

impl Pause {
    /// The sender's two stamps as times of day; `None` when their distance is unknown.
    fn stamps(&self) -> Option<String> {
        let (to, apart) = self.stamp.zip(self.sender)?;
        let from = to.saturating_sub_unsigned(apart.as_nanos() as u64);
        Some(format!("{} to {}", time_of_day(from), time_of_day(to)))
    }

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

/// The last frame of one kind of a connected source.
#[derive(Debug, Default)]
pub struct Arrivals {
    last: Option<(Instant, Option<i64>, Duration)>,
    /// The library's count of thrown-away frames at the last frame.
    dropped: i64,
}

impl Arrivals {
    /// A frame `length` long with the library's timestamp arrived `at`: the pause before it, if there
    /// was one. `dropped` is how many frames of its kind the library has thrown away so far (0.3 µs to
    /// read, so with every frame: the difference is this gap's own).
    pub fn note(
        &mut self,
        length: Duration,
        timestamp_100ns: i64,
        at: Instant,
        dropped: i64,
    ) -> Option<Pause> {
        let stamp = stamp_ns(timestamp_100ns);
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
            stamp,
            frame,
            dropped: u32::try_from(self.dropped - dropped_before).unwrap_or(0),
        })
    }
}

/// The pauses not logged yet: at most one line per [`crate::audio::UNDERRUN_LOG_EVERY`], as the
/// underruns, with the longest pause since the line before and how many there were.
#[derive(Debug, Default)]
pub struct PauseLog {
    kind: Kind,
    logged: Option<Instant>,
    longest: Option<Pause>,
    count: u64,
    /// The first pauses' stamps, as text.
    stamps: Vec<String>,
}

impl PauseLog {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    pub fn note(&mut self, p: Pause) {
        self.count += 1;
        if self.stamps.len() < NAMED_PAUSES {
            self.stamps.extend(p.stamps());
        }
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
        let count = std::mem::take(&mut self.count);
        let mut line = pause_line(self.kind, count, &longest);
        let stamps = std::mem::take(&mut self.stamps);
        if !stamps.is_empty() {
            line += &format!("; the stamps (UTC): {}", stamps.join(", "));
            let more = count - stamps.len() as u64;
            if more > 0 {
                line += &format!(" and {more} more");
            }
        }
        Some(line)
    }
}

/// `ns` since 1970 as its time of day, UTC, to the millisecond.
fn time_of_day(ns: i64) -> String {
    let ms = ns.rem_euclid(86_400_000_000_000) / 1_000_000;
    let (s, m, h) = (ms / 1000 % 60, ms / 60_000 % 60, ms / 3_600_000);
    format!("{h:02}:{m:02}:{s:02}.{:03}", ms % 1000)
}

/// The log line for `count` pauses, `p` the longest of them.
pub fn pause_line(kind: Kind, count: u64, p: &Pause) -> String {
    let (tag, whole, one) = match kind {
        Kind::Sound => ("audio", "sound", "sound frame"),
        Kind::Pictures => ("video", "pictures", "picture"),
    };
    let sender = p
        .sender
        .map_or("unknown".to_string(), |s| format!("{} ms", s.as_millis()));
    let mut thrown_away = format!(
        "{} {one}(s) were thrown away because vdisplay took them too late",
        p.dropped
    );
    if p.cause() == Cause::Both {
        thrown_away += ", and the sender's stamps pause for longer than those: the sender paused too, or a frame was lost on the way";
    }
    let late = format!(
        "the sender's stamps do not pause: the {whole} came late after the sender handed it to NDI (its machine, the way, or vdisplay)"
    );
    let follows = match p.cause() {
        _ if p.dropped > 0 => thrown_away.as_str(),
        Cause::Sender => {
            "the sender's stamps pause too: the sender paused, or a frame was lost on the way"
        }
        Cause::Way => late.as_str(),
        Cause::Both => {
            "the sender's stamps pause for a part of it: the sender paused or a frame was lost on the way, and the rest came late after the sender handed it to NDI (its machine, the way, or vdisplay)"
        }
        Cause::Unknown => {
            "whether the sender paused is unknown, a stamp is missing or they go backwards"
        }
    };
    format!(
        "{tag}: {count} pause(s) in the {whole} since the last such line, the longest: {} ms between two arrivals, {sender} between the sender's stamps (a frame is {} ms): {follows}",
        p.arrivals.as_millis(),
        p.frame.as_millis()
    )
}

#[cfg(test)]
#[path = "sound_pause_tests.rs"]
mod tests;
