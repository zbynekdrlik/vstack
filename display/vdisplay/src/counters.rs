//! The health counters (vstack#51): what a verify check reads to grade "seka-neseka". Totals are
//! atomics the threads bump; the status reports them and their rate over the last window.

use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

#[derive(Debug, Default)]
pub struct Counters {
    pub ndi_connected: AtomicBool,
    pub video_received: AtomicU64,
    /// Frames that reached the screen: page flips completed, not frames received.
    pub video_presented: AtomicU64,
    /// Frames never shown: replaced by a newer one first, or lost with a failed flip.
    pub video_dropped: AtomicU64,
    /// Frames that could not be drawn (shorter than their size claims): received = presented +
    /// dropped + unreadable (+ the one waiting).
    pub video_unreadable: AtomicU64,
    pub audio_frames: AtomicU64,
    pub audio_underruns: AtomicU64,
    /// Audio dropped because the output could not take it (its queue was full).
    pub audio_overruns: AtomicU64,
    /// Audio frames dropped because the device reopened while they were mapped for it.
    pub audio_reopen_drops: AtomicU64,
    /// Times the sound was moved (dropped or padded) to play with the picture.
    pub av_corrections: AtomicU64,
    /// The sound's delay (queued + the device's) minus the picture's measured arrival-to-flip
    /// delay (µs, + = the sound is late); 0 while no picture is shown or no device plays.
    pub av_offset_us: AtomicI64,
    /// The limiter's deepest gain reduction over the last window (milli-dB, 0 or negative).
    pub limiter_reduction_mdb: AtomicI64,
}

/// The totals at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Totals {
    pub video_received: u64,
    pub video_presented: u64,
    pub video_dropped: u64,
    pub video_unreadable: u64,
    pub audio_frames: u64,
    pub audio_underruns: u64,
    pub audio_overruns: u64,
    pub audio_reopen_drops: u64,
    pub av_corrections: u64,
}

impl Counters {
    pub fn totals(&self) -> Totals {
        let r = |a: &AtomicU64| a.load(Ordering::Relaxed);
        Totals {
            video_received: r(&self.video_received),
            video_presented: r(&self.video_presented),
            video_dropped: r(&self.video_dropped),
            video_unreadable: r(&self.video_unreadable),
            audio_frames: r(&self.audio_frames),
            audio_underruns: r(&self.audio_underruns),
            audio_overruns: r(&self.audio_overruns),
            audio_reopen_drops: r(&self.audio_reopen_drops),
            av_corrections: r(&self.av_corrections),
        }
    }

    pub fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }
}

/// Per-second rates between two readings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Rates {
    pub video_received_fps: f64,
    pub video_presented_fps: f64,
    pub video_dropped_ps: f64,
    pub audio_frames_ps: f64,
    pub audio_underruns_ps: f64,
}

impl Rates {
    /// The rates from `before` to `now` over `secs`. A non-positive window gives zeros.
    pub fn between(before: Totals, now: Totals, secs: f64) -> Self {
        if secs <= 0.0 {
            return Self::default();
        }
        let r = |a: u64, b: u64| b.saturating_sub(a) as f64 / secs;
        Self {
            video_received_fps: r(before.video_received, now.video_received),
            video_presented_fps: r(before.video_presented, now.video_presented),
            video_dropped_ps: r(before.video_dropped, now.video_dropped),
            audio_frames_ps: r(before.audio_frames, now.audio_frames),
            audio_underruns_ps: r(before.audio_underruns, now.audio_underruns),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_read_every_counter() {
        let c = Counters::default();
        Counters::add(&c.video_received, 1);
        Counters::add(&c.video_presented, 2);
        Counters::add(&c.video_dropped, 3);
        Counters::add(&c.video_unreadable, 8);
        Counters::add(&c.audio_frames, 4);
        Counters::add(&c.audio_underruns, 5);
        Counters::add(&c.audio_overruns, 6);
        Counters::add(&c.audio_reopen_drops, 9);
        Counters::add(&c.av_corrections, 7);
        assert_eq!(
            c.totals(),
            Totals {
                video_received: 1,
                video_presented: 2,
                video_dropped: 3,
                video_unreadable: 8,
                audio_frames: 4,
                audio_underruns: 5,
                audio_overruns: 6,
                audio_reopen_drops: 9,
                av_corrections: 7,
            }
        );
    }

    #[test]
    fn rates_are_per_second_over_the_window() {
        let before = Totals {
            video_received: 100,
            video_presented: 90,
            video_dropped: 1,
            video_unreadable: 0,
            audio_frames: 1000,
            audio_underruns: 0,
            audio_overruns: 0,
            audio_reopen_drops: 0,
            av_corrections: 0,
        };
        let now = Totals {
            video_received: 200,
            video_presented: 190,
            video_dropped: 3,
            video_unreadable: 0,
            audio_frames: 1094,
            audio_underruns: 2,
            audio_overruns: 0,
            audio_reopen_drops: 0,
            av_corrections: 0,
        };
        let r = Rates::between(before, now, 2.0);
        assert_eq!(
            r,
            Rates {
                video_received_fps: 50.0,
                video_presented_fps: 50.0,
                video_dropped_ps: 1.0,
                audio_frames_ps: 47.0,
                audio_underruns_ps: 1.0,
            }
        );
        assert_eq!(Rates::between(before, now, 0.0), Rates::default());
        // A counter that went backwards (never in practice) reads 0, not a wrap.
        assert_eq!(Rates::between(now, before, 1.0).video_received_fps, 0.0);
    }
}
