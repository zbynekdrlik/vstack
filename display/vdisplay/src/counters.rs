//! The health counters (vstack#51): what a verify check reads to grade "seka-neseka". Totals are
//! atomics the threads bump; the status reports them and their rate over the last window.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
pub use vdisplay_config::{Rates, Totals};

#[derive(Debug, Default)]
pub struct Counters {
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
    /// The sound's own delay: a frame's arrival to its last sample at the device's output (the
    /// queue + the device, µs); 0 while no device plays (a playing one always has a delay).
    pub sound_delay_us: AtomicI64,
    /// The picture's arrival to its flip (its path + the hold, µs); 0 until a frame is shown.
    pub picture_delay_us: AtomicI64,
    /// How long the picture waits for the sound (µs).
    pub picture_hold_us: AtomicI64,
    /// The limiter's deepest gain reduction over the last window (milli-dB, 0 or negative).
    pub limiter_reduction_mdb: AtomicI64,
    /// Why the console could not be put in graphics mode (`None` = hidden, or no console).
    pub console_error: std::sync::Mutex<Option<String>>,
    /// The NDI source connected now (`None` while not connected).
    pub ndi_source_name: std::sync::Mutex<Option<String>>,
}

impl Counters {
    /// Note the connected NDI source (`None` = disconnected).
    pub fn set_source(&self, name: Option<String>) {
        *self
            .ndi_source_name
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = name;
    }

    pub fn source(&self) -> Option<String> {
        self.ndi_source_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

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
}
