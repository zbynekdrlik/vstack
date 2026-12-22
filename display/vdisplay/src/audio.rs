//! The sound on an ALSA device (vstack#51). The pure parts are tested: the channel map, the bounded
//! queue between the NDI input and the device, and the alignment decision that keeps the sound
//! with the picture. `run_output` is the glue over cpal (the crate and version dstack's dlisten
//! uses): the device is a pin by its ALSA PCM name, a missing one plays nothing, never another.

use crate::config::{AudioSettings, AudioSource, ScreenConfig};
use crate::counters::Counters;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicBool, AtomicI64, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

/// The queue holds at most this much sound (ms); more means the device stopped taking it.
pub const QUEUE_MAX_MS: u32 = 1000;
/// The sound may sit this far from the picture before it is moved back (lip-sync stays inside
/// ±20 ms).
pub const ALIGN_TOLERANCE_US: i64 = 20_000;
/// What a drop leaves in the queue above the largest source frame and the largest device
/// callback: room for a frame that arrives late (NDI audio comes in bursts of a frame or two).
pub const FLOOR_MARGIN: Duration = Duration::from_millis(20);
/// The longest gap between two pushes the queue fills up for before it plays. A longer one is an
/// outage or a pause: it never raises the start, and sound waiting that long for more plays out.
pub const START_GAP_MAX: Duration = Duration::from_millis(200);
/// How often a missing device or a failed stream is retried.
pub const RETRY: Duration = Duration::from_secs(2);
/// A stream that fails sooner than this after opening is retried after [`RETRY`], not at once.
pub const STABLE: Duration = Duration::from_secs(5);

/// Map `src` (interleaved, `src_ch` per frame) onto `dst_ch` device channels, appending to `out`:
/// the first channels one to one, a mono source on the first two, the rest silent.
pub fn map_channels(src: &[f32], src_ch: usize, dst_ch: usize, out: &mut VecDeque<f32>) {
    if src_ch == 0 || dst_ch == 0 {
        return;
    }
    for frame in src.chunks_exact(src_ch) {
        for d in 0..dst_ch {
            out.push_back(if d < src_ch {
                frame[d]
            } else if src_ch == 1 && d == 1 {
                frame[0]
            } else {
                0.0
            });
        }
    }
}

/// How to move the sound so it plays with the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Keep,
    /// The sound is late by this much: drop it from the queue.
    Drop(Duration),
    /// The sound is early by this much: put silence before it.
    Pad(Duration),
}

/// The sound between the NDI input and the device: interleaved samples at the device's channel
/// count and the source's rate, and what the device reports about its own delay.
#[derive(Debug, Default)]
pub struct Queue {
    samples: Mutex<VecDeque<f32>>,
    /// The device's channel count (0 = no device yet).
    pub channels: AtomicU16,
    /// The source's sample rate (0 = no sound yet).
    pub rate: AtomicU32,
    /// The device's delay from a callback to playback (µs).
    pub device_delay_us: AtomicI64,
    /// A delay reading the device cannot hold (µs, 0 = none since the stream opened): the
    /// stream's timestamps jumped (vstack#77), it is reopened.
    pub refused_delay_us: AtomicU64,
    /// The sound the last callback wrote into the device (µs): it plays after `device_delay_us`.
    written_us: AtomicU64,
    /// When that was ([`clock_us`]; 0 = no callback yet).
    written_at_us: AtomicU64,
    /// The device is taking sound; underruns count only then. Cleared by an underrun: the queue
    /// fills to [`Queue::start_samples`] before it plays again.
    pub playing: AtomicBool,
    /// The callback thread set its own priority (once per stream).
    pub priority_set: AtomicBool,
    /// That `setpriority` result: 0 = done, else the errno.
    pub priority_result: AtomicI64,
    /// What the queue must last between two pushes: the larger of a frame and the sound the
    /// device took since the push before (a burst's gap), over the last windows (samples, all
    /// channels). Taken alone or inside the `samples` lock, never the other way round.
    between: Mutex<WindowMax>,
    /// The sound the device took since the last push (samples, all channels).
    since_push: AtomicUsize,
    /// The least a callback left queued since [`Queue::take_low`], in samples of all channels
    /// plus one (0 = no callback played since).
    low: AtomicUsize,
    /// The last source frame queued (samples, all channels).
    last_frame: AtomicUsize,
    /// What the open stream takes per callback (samples, all channels), kept through a `clear`.
    device_chunk: AtomicUsize,
    /// The largest device callback since the queue was cleared (samples, all channels).
    largest_chunk: AtomicUsize,
    /// Underruns since the output thread last took them (vstack#73: one log line each).
    underruns_noted: AtomicU64,
    /// `since_push` at the latest of them, as µs at the stream's rate and channels then (a
    /// close or reopen before the output thread looks must not rescale it).
    underrun_gap_us: AtomicU64,
}

/// Underruns the callback noted since the output thread last looked (vstack#73).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Underrun {
    pub count: u64,
    /// The sound the device took since the last push, at the latest one, the short callback
    /// included: one callback (`latency_ms`) = the queue was low, more = the frames came late.
    pub since_push: Duration,
}

/// At most one underrun line per this long: a source that stops while the stream plays makes
/// every callback short, and its line must not repeat 10 times a second (the line carries the
/// count of all underruns since the one before).
pub const UNDERRUN_LOG_EVERY: Duration = Duration::from_secs(10);

/// Whether an underrun line may be written at `now` after the one at `last` (`None` = none
/// yet on this stream).
pub fn underrun_log_due(last: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    last.is_none_or(|l| now.saturating_duration_since(l) >= UNDERRUN_LOG_EVERY)
}

/// The log line for `u`, with what the queue needs to play on ([`Queue::floor_duration`], not
/// what it held) and the device's delay, both as the line is written.
pub fn underrun_line(u: Underrun, needed: Duration, device: Duration) -> String {
    format!(
        "audio: {} underrun(s) since the last such line; at the latest one the device had taken {} ms since the last push (needed in the queue to play on: {} ms, device delay {} ms)",
        u.count,
        u.since_push.as_millis(),
        needed.as_millis(),
        device.as_millis()
    )
}

/// How many pushes one window of [`WindowMax`] spans (~10 s of 33 ms NDI audio frames).
pub const SIZE_WINDOW: u32 = 300;

/// A maximum over the current and the previous window of [`SIZE_WINDOW`] values: a one-off
/// value (a network hiccup's long gap) ages out instead of holding the floor up for good.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WindowMax {
    cur: usize,
    prev: usize,
    /// The second largest value of each window.
    cur_second: usize,
    prev_second: usize,
    n: u32,
}

impl WindowMax {
    pub fn note(&mut self, v: usize) {
        self.cur_second = self.cur_second.max(v.min(self.cur));
        self.cur = self.cur.max(v);
        self.n += 1;
        if self.n == SIZE_WINDOW {
            self.prev = self.cur;
            self.prev_second = self.cur_second;
            self.cur = 0;
            self.cur_second = 0;
            self.n = 0;
        }
    }

    pub fn get(&self) -> usize {
        self.cur.max(self.prev)
    }

    /// The second largest value over both windows: what came at least twice, so a burst's gap
    /// but not a one-off outage.
    pub fn repeated(&self) -> usize {
        self.cur_second
            .max(self.prev_second)
            .max(self.cur.min(self.prev))
    }
}

impl Queue {
    /// Take a callback's device delay (vstack#77): a plausible one is stored; one longer than
    /// the device can hold is not, it is kept in `refused_delay_us` and `false` asks the caller
    /// to reopen the stream (cpal's non-decreasing `playback` stays broken until then).
    pub fn note_device_delay(&self, delay: Duration, latency_ms: u32) -> bool {
        match plausible_delay(delay, latency_ms) {
            Some(d) => {
                self.device_delay_us
                    .store(d.as_micros() as i64, Ordering::Relaxed);
                true
            }
            None => {
                self.refused_delay_us.store(
                    delay.as_micros().min(u64::MAX as u128) as u64,
                    Ordering::Relaxed,
                );
                false
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<f32>> {
        self.samples.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The queued sound's length.
    pub fn queued(&self) -> Duration {
        let len = self.lock().len();
        self.samples_duration(len)
    }

    /// Append one source frame (`src_ch` channels at `rate`). A rate change empties the queue
    /// (the device stream is rebuilt for it). Past [`QUEUE_MAX_MS`] the oldest sound goes and
    /// counts as an overrun. Without a device (0 channels) only the rate is noted, so the output
    /// can open at it. Returns the frames dropped.
    pub fn push(&self, src: &[f32], src_ch: usize, rate: u32, counters: &Counters) -> usize {
        let ch = self.channels.load(Ordering::Relaxed) as usize;
        if self.rate.load(Ordering::Relaxed) != rate {
            // Under the lock, so a stream opening meanwhile (`open_at`) sees either rate whole.
            let mut q = self.lock();
            let old = self.rate.swap(rate, Ordering::Relaxed);
            if old != rate && old != 0 {
                // The open stream plays the old rate: close the queue until the output rebuilds
                // it for the new one (a burst at the wrong rate would play pitch-shifted).
                self.channels.store(0, Ordering::Relaxed);
                q.clear();
                // under the lock, as `clear`: the short fills until the rebuild are no underruns
                self.playing.store(false, Ordering::Relaxed);
                return 0;
            }
        }
        if ch == 0 {
            return 0;
        }
        // Map outside the lock: the device callback waits on it only for the copy.
        let mut mapped = VecDeque::with_capacity(src.len() / src_ch.max(1) * ch);
        map_channels(src, src_ch, ch, &mut mapped);
        self.commit(mapped, ch, rate, counters)
    }

    /// Queue `mapped` (interleaved for `ch` device channels at `rate`) unless the device was
    /// reopened with another channel count since it was mapped: that interleave no longer fits.
    /// Past the bound the oldest sound goes and counts as an overrun. Returns the frames dropped.
    pub fn commit(
        &self,
        mapped: VecDeque<f32>,
        ch: usize,
        rate: u32,
        counters: &Counters,
    ) -> usize {
        let mut q = self.lock();
        if ch == 0 {
            return 0;
        }
        if self.channels.load(Ordering::Relaxed) as usize != ch {
            // Mapped for a device that was reopened meanwhile: lost, and counted as such.
            Counters::add(&counters.audio_reopen_drops, 1);
            return mapped.len() / ch;
        }
        // Make room first, so the queue never grows past its bound (no reallocation under the
        // lock, whatever the frame's length): the oldest sound goes, then a frame longer than the
        // whole bound keeps only its newest part.
        let max = self.bound(rate, ch);
        let took = self.since_push.swap(0, Ordering::Relaxed);
        // a frame past the bound is cut to it below: it never holds the floor above the bound
        let frame = mapped.len().min(max);
        self.last_frame.store(frame, Ordering::Relaxed);
        {
            let mut between = self.between_lock();
            // before the first push of a stream there is no gap, only the wait for the source
            let took = if between.get() == 0 { 0 } else { took };
            between.note(frame.max(took));
        }
        let mut mapped = mapped;
        let over = (q.len() + mapped.len()).saturating_sub(max);
        let from_queue = over.min(q.len());
        q.drain(..from_queue);
        mapped.drain(..over - from_queue);
        q.extend(mapped);
        if over > 0 {
            Counters::add(&counters.audio_overruns, 1);
        }
        over / ch
    }

    /// Open the queue for a stream at `rate` with `ch` channels, unless the source's rate moved
    /// on while it opened (then a frame at the new rate would play at the old one): `false`, and
    /// the output reopens at the new rate.
    pub fn open_at(&self, rate: u32, ch: u16) -> bool {
        let _q = self.lock();
        if self.rate.load(Ordering::Relaxed) != rate {
            return false;
        }
        self.channels.store(ch, Ordering::Relaxed);
        true
    }

    /// Give the queue all the room it can use at `rate` and `ch` channels (its bound plus one
    /// frame's margin), so neither a push nor a pad ever reallocates under the lock.
    pub fn reserve_for(&self, rate: u32, ch: usize) {
        let mut q = self.lock();
        let want = self.bound(rate, ch) + Self::margin(rate, ch);
        let more = want.saturating_sub(q.len());
        q.reserve(more);
    }

    /// Headroom past the bound for the frame that crosses it: 100 ms, several NDI audio frames
    /// (typically 21-33 ms each).
    pub fn margin(rate: u32, ch: usize) -> usize {
        rate as usize / 10 * ch
    }

    /// The most samples the queue holds at `rate` and `ch` channels.
    pub fn max_samples(rate: u32, ch: usize) -> usize {
        (rate as u64 * QUEUE_MAX_MS as u64 / 1000) as usize * ch
    }

    /// The most samples this queue holds: [`QUEUE_MAX_MS`], or what two of the device's
    /// callbacks and a frame's margin need where that is more (`latency_ms` past 450).
    pub fn bound(&self, rate: u32, ch: usize) -> usize {
        let chunk = self.device_chunk.load(Ordering::Relaxed);
        Self::max_samples(rate, ch).max(2 * chunk + Self::margin(rate, ch))
    }

    /// The device will take `n` samples per callback (known when the stream opens).
    pub fn expect_chunk(&self, n: usize) {
        self.device_chunk.store(n, Ordering::Relaxed);
    }

    /// Move the queued sound by `a`; padding never grows it past the queue's bound. `true` when
    /// something moved (a drop finds only the queued sound: the device's own buffer stays).
    pub fn apply(&self, a: Align) -> bool {
        let mut q = self.lock();
        // Read under the lock: the queue's interleave is the channel count it holds now.
        let ch = self.channels.load(Ordering::Relaxed) as usize;
        let rate = self.rate.load(Ordering::Relaxed) as u64;
        let samples = |d: Duration| (d.as_micros() as u64 * rate / 1_000_000) as usize * ch;
        match a {
            Align::Keep => false,
            Align::Drop(d) => {
                // Never below the floor: the queue must last until the next frame arrives and
                // one callback more, or the move itself causes an underrun (vstack#51, cam1).
                let n = samples(d).min(q.len().saturating_sub(self.floor_samples(rate as u32, ch)));
                q.drain(..n);
                n > 0
            }
            Align::Pad(d) => {
                let max = self.bound(rate as u32, ch);
                let want = samples(d).min(max);
                // Allocate the silence with the lock released, sized for the whole queue too, then
                // one move under it with no reallocation: the device callback waits on this lock
                // (a std Mutex on its real-time path, held only for copies). The room is taken
                // under that same lock, so the bound holds whatever was pushed meanwhile.
                drop(q);
                let padded = VecDeque::with_capacity(want + max + Self::margin(rate as u32, ch));
                self.pad_into(padded, want, ch, rate as u32, max)
            }
        }
    }

    /// Put `want` samples of silence before the queue, inside `padded` (allocated by the caller
    /// with the lock released), unless the device was reopened with another channel count than
    /// `ch` or another rate than `rate` since: that silence was sized for the old stream. `true`
    /// when some was added.
    pub fn pad_into(
        &self,
        mut padded: VecDeque<f32>,
        want: usize,
        ch: usize,
        rate: u32,
        max: usize,
    ) -> bool {
        let mut q = self.lock();
        if self.channels.load(Ordering::Relaxed) as usize != ch
            || self.rate.load(Ordering::Relaxed) != rate
        {
            return false;
        }
        let n = want.min(max.saturating_sub(q.len()));
        padded.clear();
        padded.resize(n, 0.0f32);
        padded.append(&mut q);
        // Swap in, free the old (empty) buffer after the lock is released.
        let old = std::mem::replace(&mut *q, padded);
        drop(q);
        drop(old);
        n > 0
    }

    fn between_lock(&self) -> std::sync::MutexGuard<'_, WindowMax> {
        self.between.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The least a drop leaves queued at `rate` and `ch` channels: what the queue must last
    /// between two pushes (the largest frame or burst gap of the last windows), the largest
    /// callback, and [`FLOOR_MARGIN`].
    pub fn floor_samples(&self, rate: u32, ch: usize) -> usize {
        let margin = (rate as u64 * FLOOR_MARGIN.as_micros() as u64 / 1_000_000) as usize * ch;
        self.between_lock().get() + self.largest_chunk.load(Ordering::Relaxed) + margin
    }

    /// What must be queued before a callback of `chunk` samples starts to play (vstack#51, cam1
    /// 16.12.2026: started with less, every frame a few ms late was an underrun, at any
    /// `latency_ms`): the callback and the frame due before the next one, or a burst's gap if
    /// that is longer (one seen at least twice, up to [`START_GAP_MAX`]), and [`FLOOR_MARGIN`].
    /// A one-off outage is left out: `lip_sync` would keep the delay it adds for good.
    pub fn start_samples(&self, chunk: usize, rate: u32, ch: usize) -> usize {
        let samples = |d: Duration| (rate as u64 * d.as_micros() as u64 / 1_000_000) as usize * ch;
        let gap = self.between_lock().repeated();
        let gap = if gap > samples(START_GAP_MAX) { 0 } else { gap };
        let need = (chunk + self.last_frame.load(Ordering::Relaxed)).max(gap);
        (need + samples(FLOOR_MARGIN)).min(self.bound(rate, ch))
    }

    /// Forget the sizes the floor is built from (a new source sends its own frame sizes).
    pub fn forget_sizes(&self) {
        *self.between_lock() = WindowMax::default();
        self.since_push.store(0, Ordering::Relaxed);
        self.last_frame.store(0, Ordering::Relaxed);
        self.largest_chunk.store(0, Ordering::Relaxed);
    }

    /// Fill `out` from the queue; silence where it ran short. `true` = it ran short.
    pub fn fill<T: SizedSample + FromSample<f32>>(&self, out: &mut [T]) -> bool {
        self.largest_chunk.fetch_max(out.len(), Ordering::Relaxed);
        self.since_push.fetch_add(out.len(), Ordering::Relaxed);
        self.fill_from(&mut self.lock(), out)
    }

    /// [`Self::fill`] from the samples its caller has locked.
    fn fill_from<T: SizedSample + FromSample<f32>>(
        &self,
        q: &mut VecDeque<f32>,
        out: &mut [T],
    ) -> bool {
        let mut short = false;
        for o in out.iter_mut() {
            *o = T::from_sample(q.pop_front().unwrap_or_else(|| {
                short = true;
                0.0
            }));
        }
        if !short {
            // under the samples lock, as `clear` resets it: a clear never lands between a full
            // fill and its mark (vstack#67 review 5)
            self.playing.store(true, Ordering::Relaxed);
        }
        short
    }

    /// One device callback at `now`: silence while the queue fills up ([`Self::start_samples`],
    /// at the start and after an underrun), else the queued sound; a short one is an underrun.
    /// It starts at that level exactly: the queue is looked at once per callback, so what came
    /// above it would stay as a delay of up to one callback more.
    pub fn play<T: SizedSample + FromSample<f32>>(
        &self,
        out: &mut [T],
        now: std::time::Instant,
        counters: &Counters,
    ) {
        let rate = self.rate.load(Ordering::Relaxed);
        self.largest_chunk.fetch_max(out.len(), Ordering::Relaxed);
        let waited = self.since_push.fetch_add(out.len(), Ordering::Relaxed);
        // One lock for the drain and the device's reading: `audio_delay_us` reads both under it.
        let mut q = self.lock();
        let ch = self.channels.load(Ordering::Relaxed) as usize;
        let mut filling = false;
        if !self.playing.load(Ordering::Relaxed) {
            let level = self.start_samples(out.len(), rate, ch);
            let gap_max = (rate as u64 * START_GAP_MAX.as_millis() as u64 / 1000) as usize * ch;
            // a callback longer than the cap makes every gap as long as itself
            let gap_max = gap_max.max(out.len());
            // Nothing pushed for that long: what waits (too short to start on) plays out now.
            let paused = waited > gap_max && !q.is_empty();
            filling = q.len() < level && !paused;
            // Bursts further apart than the level counts on need all they bring.
            if self.between_lock().repeated() <= gap_max {
                let excess = q.len().saturating_sub(level);
                q.drain(..excess);
            }
        }
        if filling {
            out.fill(T::from_sample(0.0));
        } else {
            if self.fill_from(&mut q, out) {
                self.note_fill(true, counters);
                self.playing.store(false, Ordering::Relaxed);
            }
            // under the samples lock, as `take_low`: neither loses the other's value
            let left = q.len() + 1;
            let low = match self.low.load(Ordering::Relaxed) {
                0 => left,
                low => low.min(left),
            };
            self.low.store(low, Ordering::Relaxed);
        }
        let written = self.samples_duration(out.len()).as_micros() as u64;
        self.written_us.store(written, Ordering::Relaxed);
        self.written_at_us.store(clock_us(now), Ordering::Relaxed);
    }

    /// The least sound a callback left queued since the last call; `None` when none played.
    pub fn take_low(&self) -> Option<Duration> {
        let _q = self.lock();
        match self.low.swap(0, Ordering::Relaxed) {
            0 => None,
            n => Some(self.samples_duration(n - 1)),
        }
    }

    /// The sound still in the device at `now` (µs): what the last callback found there and what
    /// it wrote, less the time played since.
    fn in_device_us(&self, now: std::time::Instant) -> i64 {
        let held = self.device_delay_us.load(Ordering::Relaxed)
            + self.written_us.load(Ordering::Relaxed) as i64;
        let played = match self.written_at_us.load(Ordering::Relaxed) {
            0 => 0,
            at => clock_us(now).saturating_sub(at) as i64,
        };
        (held - played).max(0)
    }

    /// After a device callback: a short fill is an underrun once the device has played (a full
    /// one marked it playing in `fill`).
    pub fn note_fill(&self, short: bool, counters: &Counters) {
        if short && self.playing.load(Ordering::Relaxed) {
            Counters::add(&counters.audio_underruns, 1);
            let gap = self.samples_duration(self.since_push.load(Ordering::Relaxed));
            // the gap first, then the count: a taken count has at least its own gap stored
            self.underrun_gap_us
                .store(gap.as_micros() as u64, Ordering::Relaxed);
            self.underruns_noted.fetch_add(1, Ordering::Release);
        }
    }

    /// The underruns noted since the last call, if any (the output thread logs them). The gap
    /// is the latest one noted (one the callback notes meanwhile may already be in it): a log
    /// line, nothing decides on it.
    pub fn take_underrun(&self) -> Option<Underrun> {
        // Acquire pairs with the callback's Release: the gap stored before the count is seen
        let count = self.underruns_noted.swap(0, Ordering::Acquire);
        if count == 0 {
            return None;
        }
        let gap = self.underrun_gap_us.load(Ordering::Relaxed);
        Some(Underrun {
            count,
            since_push: Duration::from_micros(gap),
        })
    }

    /// The underruns to log at `now`, if a line is due after the one at `last` (then `last`
    /// becomes `now`); while not due they keep adding up for the next line.
    pub fn underrun_to_log(
        &self,
        last: &mut Option<std::time::Instant>,
        now: std::time::Instant,
    ) -> Option<Underrun> {
        if !underrun_log_due(*last, now) {
            return None;
        }
        let u = self.take_underrun()?;
        *last = Some(now);
        Some(u)
    }

    /// The floor at the stream's own `rate` and `ch` (vstack#73 review 4: a new source rate may
    /// already be in `rate` while this stream still plays the old one).
    pub fn floor_duration(&self, rate: u32, ch: usize) -> Duration {
        if rate == 0 || ch == 0 {
            return Duration::ZERO;
        }
        let n = self.floor_samples(rate, ch) as u64;
        Duration::from_micros(n / ch as u64 * 1_000_000 / rate as u64)
    }

    /// `n` interleaved samples at the queue's channel count and rate.
    pub fn samples_duration(&self, n: usize) -> Duration {
        let ch = self.channels.load(Ordering::Relaxed) as u64;
        let rate = self.rate.load(Ordering::Relaxed) as u64;
        if ch == 0 || rate == 0 {
            return Duration::ZERO;
        }
        Duration::from_micros(n as u64 / ch * 1_000_000 / rate)
    }

    /// On a stream's first callback: put this (the callback's) thread at [`AUDIO_NICE`] and keep
    /// the result for the log. Later callbacks do nothing.
    pub fn raise_priority_once(&self) {
        // The result first, then the flag the output thread reads it by (one callback thread).
        if !self.priority_set.load(Ordering::Acquire) {
            self.priority_result
                .store(raise_priority(), Ordering::Relaxed);
            self.priority_set.store(true, Ordering::Release);
        }
    }

    /// Empty the queue for a new stream; the floor's sizes start over with it, and a short fill
    /// counts as an underrun only once the device has played again (vstack#67 review 4: a
    /// screen moved to another source waits for its first sound, no underrun).
    pub fn clear(&self) {
        let mut q = self.lock();
        q.clear();
        // under the lock: a short fill after the clear never sees the old `playing`
        self.playing.store(false, Ordering::Relaxed);
        drop(q);
        // an underrun of the stream before is not logged against the next one (best effort: a
        // callback already past its `playing` check may still add one count after this)
        self.underruns_noted.store(0, Ordering::Relaxed);
        self.forget_sizes();
    }
}

/// Run the sound output until `running` clears: open the configured device at the source's rate,
/// rebuild on a config change, a rate change or a stream error, retry a missing device.
pub fn run_output(
    mut config: watch::Receiver<ScreenConfig>,
    queue: Arc<Queue>,
    counters: Arc<Counters>,
    running: Arc<AtomicBool>,
) {
    let mut warned: Option<String> = None;
    // a refused delay was logged and no stream has played past STABLE since (vstack#77)
    let mut refused_logged = false;
    // across reopens: a source that flaps must not log more than one line per period
    let mut last_underrun_log = None;
    while running.load(Ordering::Relaxed) {
        let whole = config.borrow().clone();
        let cfg = whole.audio.clone();
        let rate = queue.rate.load(Ordering::Relaxed);
        if cfg.source == AudioSource::Off || rate == 0 {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let failed = Arc::new(AtomicBool::new(false));
        match open_stream(&cfg, rate, &queue, &counters, &failed) {
            Ok(stream) => {
                let opened = std::time::Instant::now();
                let mut priority_logged = false;
                // Only the sound's own settings reopen it: a picture-only change keeps it playing.
                while running.load(Ordering::Relaxed)
                    && !failed.load(Ordering::Relaxed)
                    && !whole.reconfigures_sound(&config.borrow_and_update())
                    && queue.rate.load(Ordering::Relaxed) == rate
                    // A rate change closes the queue; a change back within one poll leaves the
                    // rate equal, so a closed queue reopens the stream too.
                    && queue.channels.load(Ordering::Relaxed) != 0
                {
                    if !priority_logged && queue.priority_set.load(Ordering::Acquire) {
                        priority_logged = true;
                        match queue.priority_result.load(Ordering::Relaxed) {
                            0 => tracing::info!("audio: callback thread at nice {AUDIO_NICE}"),
                            e => tracing::warn!(
                                "audio: callback thread stays at the unit's nice (errno {e})"
                            ),
                        }
                    }
                    let now = std::time::Instant::now();
                    if let Some(u) = queue.underrun_to_log(&mut last_underrun_log, now) {
                        let ch = queue.channels.load(Ordering::Relaxed) as usize;
                        let needed = queue.floor_duration(rate, ch);
                        let device = queue.device_delay_us.load(Ordering::Relaxed).max(0) as u64;
                        tracing::warn!(
                            "{}",
                            underrun_line(u, needed, Duration::from_micros(device))
                        );
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                // The stream first: no callback may run after its flags are cleared.
                drop(stream);
                queue.priority_set.store(false, Ordering::Relaxed);
                queue.playing.store(false, Ordering::Relaxed);
                queue.device_delay_us.store(0, Ordering::Relaxed);
                queue.written_us.store(0, Ordering::Relaxed);
                queue.written_at_us.store(0, Ordering::Relaxed);
                let refused = queue.refused_delay_us.swap(0, Ordering::Relaxed);
                let played_on = opened.elapsed() >= STABLE;
                if let Some(line) =
                    refused_to_log(refused, cfg.latency_ms, played_on, &mut refused_logged)
                {
                    tracing::warn!("{line}");
                }
                queue.channels.store(0, Ordering::Relaxed);
                counters.limiter_reduction_mdb.store(0, Ordering::Relaxed);
                tracing::info!("audio: {} closed (config, rate or stream change)", cfg.pcm);
                if failed.load(Ordering::Relaxed) && opened.elapsed() < STABLE {
                    // A stream that dies right after opening is retried like a failed open.
                    std::thread::sleep(RETRY);
                } else {
                    warned = None;
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if warned.as_deref() != Some(msg.as_str()) {
                    tracing::warn!("audio: {}: {msg}; retrying every {RETRY:?}", cfg.pcm);
                    warned = Some(msg);
                }
                std::thread::sleep(RETRY);
            }
        }
    }
}

fn open_stream(
    cfg: &AudioSettings,
    rate: u32,
    queue: &Arc<Queue>,
    counters: &Arc<Counters>,
    failed: &Arc<AtomicBool>,
) -> anyhow::Result<cpal::Stream> {
    let host = cpal::default_host();
    let id: cpal::DeviceId = format!("alsa:{}", cfg.pcm)
        .parse()
        .map_err(|e| anyhow::anyhow!("device id: {e}"))?;
    let device = host
        .device_by_id(&id)
        .ok_or_else(|| anyhow::anyhow!("no such ALSA playback device"))?;
    let default = device
        .default_output_config()
        .map_err(|e| anyhow::anyhow!("reading its config: {e}"))?;
    let channels = default.channels();
    let frames = buffer_frames(rate, cfg.latency_ms);
    let config = cpal::StreamConfig {
        channels,
        sample_rate: rate,
        buffer_size: cpal::BufferSize::Fixed(frames),
    };
    queue.clear();
    queue.expect_chunk(frames as usize * channels as usize);
    let stream = match default.sample_format() {
        cpal::SampleFormat::F32 => {
            build::<f32>(&device, config, cfg.latency_ms, queue, counters, failed)
        }
        cpal::SampleFormat::I16 => {
            build::<i16>(&device, config, cfg.latency_ms, queue, counters, failed)
        }
        cpal::SampleFormat::I32 => {
            build::<i32>(&device, config, cfg.latency_ms, queue, counters, failed)
        }
        f => anyhow::bail!("sample format {f} not supported"),
    }?;
    stream
        .play()
        .map_err(|e| anyhow::anyhow!("starting the stream: {e}"))?;
    // Only a playing stream takes sound: a failed open leaves the queue closed (0 channels).
    queue.reserve_for(rate, channels as usize);
    if !queue.open_at(rate, channels) {
        anyhow::bail!("the source rate changed while the stream opened");
    }
    tracing::info!(
        "audio: playing on {} ({channels} ch, {rate} Hz, {} sample format, {} ms buffer)",
        cfg.pcm,
        default.sample_format(),
        cfg.latency_ms
    );
    Ok(stream)
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    latency_ms: u32,
    queue: &Arc<Queue>,
    counters: &Arc<Counters>,
    failed: &Arc<AtomicBool>,
) -> anyhow::Result<cpal::Stream> {
    let (q, c, f, f2) = (
        queue.clone(),
        counters.clone(),
        failed.clone(),
        failed.clone(),
    );
    device
        .build_output_stream(
            config,
            move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
                q.raise_priority_once();
                let ts = info.timestamp();
                take_device_delay(&q, ts.playback.duration_since(ts.callback), latency_ms, &f);
                q.play(out, std::time::Instant::now(), &c);
            },
            move |e: cpal::Error| {
                tracing::warn!("audio: stream error: {e}");
                f2.store(true, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| anyhow::anyhow!("opening the stream: {e}"))
}

/// The nice level of the sound's callback thread. The unit runs the service at Nice=19 so the
/// picture never competes with a capture on the box; the sound's callback must not starve
/// (an underrun is audible), so it takes the normal level back (the box grants the privilege).
pub const AUDIO_NICE: i32 = 0;

/// Set the calling thread's nice to [`AUDIO_NICE`]: 0 = done, else the errno.
pub fn raise_priority() -> i64 {
    let tid = unsafe { libc::gettid() } as libc::id_t;
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, AUDIO_NICE) } == 0 {
        0
    } else {
        // The errno setpriority just set (read before anything else can overwrite it).
        (unsafe { *libc::__errno_location() }) as i64
    }
}

/// The longest device delay (callback to playback) a reading may show for a stream opened at
/// `latency_ms`: never less than 1 s, else 8 device buffers (cpal's ALSA buffer is 2 periods of
/// `latency_ms`; an `hdmi:`/`plughw:` plugin may add to it). A longer reading is not a delay
/// (vstack#77): cpal keeps `playback` non-decreasing, so after its timestamp clock steps back
/// `playback - callback` reads the step until the stream is reopened. A step shorter than this
/// bound is not caught, and needs no reopen: the inflated reading falls 1 s per s, so it is gone
/// within the bound itself.
pub fn max_device_delay(latency_ms: u32) -> Duration {
    Duration::from_secs(1).max(Duration::from_millis(latency_ms as u64 * 8))
}

/// The device delay a callback read, or `None` when it is longer than the device can hold
/// ([`max_device_delay`]): the stream's timestamps are broken until it is reopened.
pub fn plausible_delay(delay: Duration, latency_ms: u32) -> Option<Duration> {
    (delay <= max_device_delay(latency_ms)).then_some(delay)
}

/// A callback's device delay (vstack#77): stored, or, when the device cannot hold it, the stream
/// is marked failed so the output thread reopens it (a new stream, a new cpal clamp floor).
pub fn take_device_delay(q: &Queue, delay: Duration, latency_ms: u32, failed: &AtomicBool) {
    if !q.note_device_delay(delay, latency_ms) {
        failed.store(true, Ordering::Relaxed);
    }
}

/// Whether a refused delay is logged now, for a stream that just closed (vstack#77): once until
/// a stream plays past `STABLE` (`played_on`), so a lasting jump reopened every `RETRY` does not
/// log each time, and a new jump after a stream that played on logs again. Returns the line.
pub fn refused_to_log(
    refused_us: u64,
    latency_ms: u32,
    played_on: bool,
    logged: &mut bool,
) -> Option<String> {
    if played_on {
        *logged = false;
    }
    if refused_us == 0 || *logged {
        return None;
    }
    *logged = true;
    Some(refused_line(Duration::from_micros(refused_us), latency_ms))
}

/// The log line of a refused delay reading (vstack#77).
pub fn refused_line(delay: Duration, latency_ms: u32) -> String {
    format!(
        "audio: the device's timestamps jumped (a delay of {:.1} s read, at most {} ms possible): reopening the stream",
        delay.as_secs_f64(),
        max_device_delay(latency_ms).as_millis()
    )
}

/// The device buffer for `latency_ms` at `rate`, at least 64 frames.
pub fn buffer_frames(rate: u32, latency_ms: u32) -> u32 {
    (rate as u64 * latency_ms as u64 / 1000).max(64) as u32
}

/// The ALSA playback devices by the PCM id `audio.pcm` takes (`GET /api/sources`).
/// And why a device (or the whole list) could not be read.
pub fn list_pcms() -> (Vec<String>, Vec<String>) {
    let devices = match cpal::default_host().output_devices() {
        Ok(d) => d,
        Err(e) => return (Vec::new(), vec![format!("alsa: {e}")]),
    };
    vdisplay_config::split_read(
        devices.map(|d| d.id().map(|id| id.id().to_string())),
        "alsa: a device's id",
    )
}

/// `t` as µs on the process's own monotonic scale, never 0 (an atomic holds it; 0 = unset).
fn clock_us(t: std::time::Instant) -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = *START.get_or_init(|| t);
    t.saturating_duration_since(start).as_micros() as u64 + 1
}

/// How long a sound queued at `now` takes to reach the device's output (µs).
pub fn audio_delay_us(queue: &Queue, now: std::time::Instant) -> i64 {
    let q = queue.lock();
    let queued = queue.samples_duration(q.len()).as_micros() as i64;
    queued + queue.in_device_us(now)
}

#[cfg(test)]
#[path = "audio_tests.rs"]
mod tests;
