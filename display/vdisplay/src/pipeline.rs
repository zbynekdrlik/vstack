//! The threads between the NDI source and the outputs (vstack#51). One NDI connection carries
//! picture and sound, so both come from the same source by construction. The input thread hands
//! the newest picture to the video thread (a frame not yet shown is replaced, never queued behind)
//! and the sound to the audio queue, moved to play with the picture. The video thread presents
//! on vblank and measures each frame's arrival-to-screen delay, which the sound is aligned to.

use crate::audio::{self, Queue};
use crate::comeback::{is_black, Comeback, Returns, Step, LOST};
use crate::config::{
    AudioSettings, AudioSource, AudioSync, ScreenConfig, VideoBandwidth, VideoSettings,
};
use crate::counters::{Counters, Lost};
use crate::kms::{KmsOutput, Picture};
use crate::library::start;
use crate::limiter::Processor;
use crate::present::{pool_max, Canvas, Drawer, Drawn, Fade, Mailbox, Pool, Screen, WALL_ROOM};
use crate::rate_match::RateMatch;
use crate::sound_pause::{sound_length, Arrivals, Cause, Kind, PauseLog, PictureLength};
use crate::wall::Seat;
use av_ndi::library_choice::{NdiLibraryChoice, Receiver};
use av_ndi::ndi::{
    Held, HeldVideo, NdiLibrary, ReceivedAudio, ReceivedFrame, RecvBandwidth, RecvColor,
    RecvOptions,
};
use av_ndi::preview_source::{
    pick_preview_source, resolve_followed_preview_source, DiscoveredSource, DEFAULT_PREVIEW_SOURCE,
    STRIH_DNS_NAME,
};
use std::collections::VecDeque;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// How often a missing source or output is retried.
pub const RETRY: Duration = Duration::from_secs(2);
/// A source failing sooner than this after connecting is retried after [`RETRY`], not at once.
pub const STABLE: Duration = Duration::from_secs(5);
/// No frame of either kind for this long = the source is gone: reconnect.
pub const SOURCE_SILENT: Duration = Duration::from_secs(5);
/// How long the finder looks for a named source / the fleet default (camera-box #1362's window).
pub const FIND_NAMED_SECS: u32 = 10;
pub const FIND_DEFAULT_SECS: u32 = 30;
/// The smoothing of the measured video delay (a new frame's weight).
pub const DELAY_WEIGHT: f64 = 0.1;
/// The sound moves only after this many audio frames in a row lay out of the tolerance on the
/// same side (~0.2-0.3 s of NDI audio frames, 21-33 ms each): the queue's depth swings by a frame and the device
/// buffer between callbacks, and moving the sound on that jitter would be audible.
pub const ALIGN_CONFIRM: u32 = 10;

/// How often the limiter's deepest reduction is published.
pub const REDUCTION_PERIOD: Duration = Duration::from_secs(1);

/// No frame since `last` for longer than [`SOURCE_SILENT`] at `now`.
pub fn silent(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) > SOURCE_SILENT
}

/// The sound's way from an NDI frame to the queue: gain and limiter (rebuilt for a new rate or
/// config), the queue, the alignment to the picture, and the counters.
pub struct AudioPath {
    cfg: AudioSettings,
    processor: Option<(u32, Processor)>,
    last_reduction: Instant,
    /// The side of the move the last frames needed ([`Move::side`]), and how many in a row.
    streak: Option<(i64, u32)>,
    /// Keeps the sound at the device's clock (vstack#51).
    rate_match: RateMatch,
    /// The last frame could not be converted: only the first such frame is logged.
    unconverted: bool,
}

impl AudioPath {
    pub fn new(cfg: AudioSettings, now: Instant) -> Self {
        Self {
            cfg,
            processor: None,
            last_reduction: now,
            streak: None,
            rate_match: RateMatch::default(),
            unconverted: false,
        }
    }

    /// A new audio config: the next frame builds its processor from it.
    pub fn set_config(&mut self, cfg: AudioSettings) {
        self.cfg = cfg;
        self.processor = None;
    }

    /// Take one NDI audio frame: nothing unless the sound's source is NDI. `picture` carries
    /// the picture's measured path and its hold, which the alignment moves.
    pub fn on_audio<F: DelayItem>(
        &mut self,
        mut a: ReceivedAudio,
        now: Instant,
        queue: &Queue,
        counters: &Counters,
        picture: &Shared<F>,
    ) {
        if self.cfg.source != AudioSource::Ndi {
            no_sound(picture, counters);
            return;
        }
        // Before the limiter: its ceiling holds for what the device gets.
        let playing = queue.playing.load(Ordering::Relaxed);
        a.interleaved_f32 =
            self.at_device_rate(a.interleaved_f32, a.sample_rate, a.channels, playing);
        let cfg = &self.cfg;
        let p = match &mut self.processor {
            Some((rate, p)) if *rate == a.sample_rate => p,
            slot => {
                let p = Processor::new(cfg.gain_db, cfg.limiter_ceiling_dbfs, a.sample_rate);
                &mut slot.insert((a.sample_rate, p)).1
            }
        };
        p.process(&mut a.interleaved_f32, a.channels as usize);
        if now.saturating_duration_since(self.last_reduction) >= REDUCTION_PERIOD {
            let db = p.take_reduction_db();
            counters
                .limiter_reduction_mdb
                .store((db * 1000.0).round() as i64, Ordering::Relaxed);
            self.last_reduction = now;
        }
        // a frame shorter than the converter's block may give nothing yet
        if !a.interleaved_f32.is_empty() {
            queue.push(
                &a.interleaved_f32,
                a.channels as usize,
                a.sample_rate,
                counters,
            );
        }
        Counters::add(&counters.audio_frames, 1);
        let ch = queue.channels.load(Ordering::Relaxed) as usize;
        if ch == 0 {
            // No device playing: no sound to wait for, nothing to align.
            no_sound(picture, counters);
            self.streak = None;
            return;
        }
        let audio_us = audio::audio_delay_us(queue, now);
        counters.sound_delay_us.store(audio_us, Ordering::Relaxed);
        if let Err(e) = self
            .rate_match
            .observe(audio_us as f64 / 1e6, queue.take_low())
        {
            tracing::warn!("audio: the sound's rate was not moved: {e}");
        }
        let mppm = (self.rate_match.applied_ppm() * 1000.0).round() as i64;
        counters.sound_rate_mppm.store(mppm, Ordering::Relaxed);
        let path_us = picture.video_delay_us.load(Ordering::Relaxed);
        if path_us == NO_DELAY {
            // No picture on screen: nothing to compare, the sound plays as it comes.
            counters.av_offset_us.store(0, Ordering::Relaxed);
            self.streak = None;
            return;
        }
        // the wait asked for (the picture slews to it): a move is planned against where it goes
        let hold_us = picture.hold_target_us.load(Ordering::Relaxed);
        let rate = queue.rate.load(Ordering::Relaxed);
        let floor_us = samples_us(queue.floor_samples(rate, ch), rate, ch);
        let m = plan(
            cfg.sync,
            audio_us,
            queue.queued().as_micros() as i64,
            floor_us,
            path_us,
            hold_us,
        );
        // a streak counts only frames needing a move to the same side
        let side = m.side(hold_us);
        self.streak = if m.is_keep(hold_us) {
            None
        } else {
            match self.streak {
                Some((s, n)) if s == side => Some((s, n + 1)),
                _ => Some((side, 1)),
            }
        };
        if matches!(self.streak, Some((_, n)) if n >= ALIGN_CONFIRM) {
            // Counted only when something moved: at the floor with the hold at its bound there
            // is nothing left to move, and av_offset_ms shows what remains.
            let mut moved = false;
            if !m.drop.is_zero() {
                moved |= queue.apply(audio::Align::Drop(m.drop));
            }
            if !m.pad.is_zero() {
                moved |= queue.apply(audio::Align::Pad(m.pad));
            }
            if moved {
                self.rate_match.restart();
            }
            if picture.set_hold(Duration::from_micros(m.hold_us as u64)) {
                moved = true;
                let (from, to) = (hold_us / 1000, m.hold_us / 1000);
                let (sound, path) = (audio_us / 1000, path_us / 1000);
                tracing::info!(
                    "sync: the picture's wait {from} -> {to} ms (sound {sound} ms, picture path \
                     {path} ms, {:?})",
                    cfg.sync
                );
            }
            if moved {
                Counters::add(&counters.av_corrections, 1);
            }
            self.streak = None;
        }
        let audio_us = audio::audio_delay_us(queue, now);
        counters.sound_delay_us.store(audio_us, Ordering::Relaxed);
        counters.av_offset_us.store(
            audio_us - path_us - picture.hold_us.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
    }

    /// The samples at the device's clock while it plays; as they came where that fails (logged).
    fn at_device_rate(
        &mut self,
        samples: Vec<f32>,
        rate: u32,
        channels: u32,
        playing: bool,
    ) -> Vec<f32> {
        let converted = self
            .rate_match
            .convert(&samples, rate, channels as usize, playing);
        let first = newly(&mut self.unconverted, converted.is_err());
        match converted {
            Ok(converted) => converted.unwrap_or(samples),
            Err(e) => {
                if first {
                    tracing::warn!("audio: the sound plays unconverted: {e}");
                }
                samples
            }
        }
    }
}

/// `is` became true: it was not at the last call, which `was` keeps.
fn newly(was: &mut bool, is: bool) -> bool {
    let before = std::mem::replace(was, is);
    is && !before
}

/// `n` interleaved samples of `ch` channels at `rate` as µs.
fn samples_us(n: usize, rate: u32, ch: usize) -> i64 {
    if rate == 0 || ch == 0 {
        return 0;
    }
    (n as u64 / ch as u64 * 1_000_000 / rate as u64) as i64
}

/// No sound plays (off, no device, gone silent): the picture waits for nothing (slewed back),
/// and the status shows no sound delay or offset.
fn no_sound<F: DelayItem>(picture: &Shared<F>, counters: &Counters) {
    picture.set_hold(Duration::ZERO);
    counters.sound_delay_us.store(0, Ordering::Relaxed);
    counters.sound_rate_mppm.store(0, Ordering::Relaxed);
    counters.av_offset_us.store(0, Ordering::Relaxed);
}

/// One alignment step: what to drop from or pad before the queued sound, and the picture's new
/// hold (µs, 0..=MAX_PICTURE_HOLD).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Move {
    pub drop: Duration,
    pub pad: Duration,
    pub hold_us: i64,
}

impl Move {
    /// The side of the move against the current hold `hold_us` (-1 = the sound earlier against
    /// the picture, +1 = later): the sound's own move when it moves (a drop -1, a pad +1), else
    /// the picture's wait (a longer one -1, a shorter one +1). Never the net effect on the A/V
    /// offset (vstack#73): a `lowest_latency` trim drops the excess and cuts the wait by as
    /// much, that net is ~0 and its sign flipped on µs rounding, so the trim never confirmed.
    pub fn side(&self, hold_us: i64) -> i64 {
        if !self.drop.is_zero() {
            -1
        } else if !self.pad.is_zero() {
            1
        } else {
            -(self.hold_us - hold_us).signum()
        }
    }

    /// Nothing to do against the current hold `hold_us`.
    pub fn is_keep(&self, hold_us: i64) -> bool {
        self.drop.is_zero() && self.pad.is_zero() && self.hold_us == hold_us
    }
}

/// How to bring the sound (`audio_us`: queued + device; `queued_us` of it in the queue, which
/// never goes below `floor_us`) and the picture (`path_us` its own path, `hold_us` its wait)
/// together (vstack#51, owner 8.12.2026: the sound sets the pace).
/// - The sound is never held back for the picture to catch up: a later sound is met by the
///   picture waiting, bounded by [`MAX_PICTURE_HOLD`].
/// - `lowest_latency` keeps the queue at its floor (anything above it beyond the tolerance goes)
///   and never pads: an earlier sound than a slower picture is only reported.
/// - `lip_sync` drops a late sound only down to the floor, and pads an early one once the
///   picture no longer waits.
pub fn plan(
    sync: AudioSync,
    audio_us: i64,
    queued_us: i64,
    floor_us: i64,
    path_us: i64,
    hold_us: i64,
) -> Move {
    let tol = audio::ALIGN_TOLERANCE_US;
    let excess = (queued_us - floor_us).max(0);
    let offset = audio_us - (path_us + hold_us);
    let drop_us = match sync {
        AudioSync::LowestLatency if excess > tol => excess,
        _ if offset > tol => offset.min(excess),
        _ => 0,
    };
    let audio_us = audio_us - drop_us;
    let max = MAX_PICTURE_HOLD.as_micros() as i64;
    let hold = if (audio_us - (path_us + hold_us)).abs() > tol {
        (audio_us - path_us).clamp(0, max)
    } else {
        hold_us
    };
    // Padded only with no wait left: a kept wait leaves the sound inside the tolerance, a
    // maximal one means the sound is later than the picture.
    let early = path_us - audio_us;
    let pad_us = if sync == AudioSync::LipSync && early > tol {
        early
    } else {
        0
    };
    Move {
        drop: Duration::from_micros(drop_us as u64),
        pad: Duration::from_micros(pad_us as u64),
        hold_us: hold,
    }
}

/// `Shared::video_delay_us` before a frame reached the screen (or after the output was lost): no
/// delay measured, so the sound is never moved to it.
pub const NO_DELAY: i64 = i64::MIN;

/// The longest the picture waits for a later sound (vstack#51): past it the offset stays and
/// the health says so.
pub const MAX_PICTURE_HOLD: Duration = Duration::from_millis(300);
/// The most frames held for that wait (300 ms at 60 fps is 18).
pub const MAX_HELD_FRAMES: usize = 20;
/// The most picture bytes held (20 1080p BGRX frames are ~166 MB; 4K frames hit this first).
pub const MAX_HELD_BYTES: usize = 256 << 20;
/// How far the picture's wait moves per frame shown: slewed, never stepped (rig doctrine, as
/// the genlock pairing's holds), so a new wait neither freezes the picture nor skips frames
/// (4 ms per frame: 95 ms in ~0.8 s at 30 fps).
pub const HOLD_STEP_US: i64 = 4_000;

/// What the delay line holds: its size counts against [`MAX_HELD_BYTES`]. Since vstack#51's draw
/// on arrival these are drawn output buffers ([`Drawn`]); a copied frame works too (tests).
pub trait DelayItem {
    fn bytes(&self) -> usize;
    /// How long after its arrival it is due, besides the wait for the sound (a wall's).
    fn wait(&self) -> Duration;
}

/// A picture the screen can draw: the library's own buffer ([`HeldVideo`], drawn without a copy and
/// freed when dropped, vstack#51) or a copied frame.
pub trait VideoFrame {
    fn fourcc(&self) -> u32;
    fn picture(&self) -> Picture<'_>;
    /// The sender's stamp a wall pairs its pictures by (100 ns units).
    fn stamp(&self) -> i64;
}

impl VideoFrame for HeldVideo {
    fn stamp(&self) -> i64 {
        self.handed_over_100ns()
    }
    fn fourcc(&self) -> u32 {
        HeldVideo::fourcc(self)
    }
    fn picture(&self) -> Picture<'_> {
        Picture {
            data: self.data(),
            width: self.width() as usize,
            height: self.height() as usize,
            stride: self.stride() as usize,
        }
    }
}

impl VideoFrame for ReceivedFrame {
    fn stamp(&self) -> i64 {
        self.timecode_100ns
    }
    fn fourcc(&self) -> u32 {
        self.fourcc
    }
    fn picture(&self) -> Picture<'_> {
        Picture {
            data: &self.data,
            width: self.width as usize,
            height: self.height as usize,
            stride: self.stride as usize,
        }
    }
}

/// The pictures waiting for the screen (drawn output buffers, vstack#51), the picture's wait for
/// the sound and its measured delay.
pub struct Shared<F = Drawn> {
    /// Frames by arrival, oldest first. A frame is due at its arrival + the hold; the screen
    /// takes the newest due one and the older due ones are dropped (newest wins). With no hold
    /// at most one waits. Its room for [`MAX_HELD_FRAMES`] + 1 is reserved at creation: no
    /// allocation per frame.
    held: Mutex<VecDeque<(F, Instant)>>,
    ready: Condvar,
    /// A frame's own path, from its due time (arrival + hold) to its flip, smoothed (µs);
    /// [`NO_DELAY`] until one is measured. The hold is not in it: the picture's whole delay is
    /// this + `hold_us`.
    pub video_delay_us: AtomicI64,
    /// How long a frame waits for the sound now (µs): moves toward `hold_target_us` by
    /// [`HOLD_STEP_US`] per frame shown.
    pub hold_us: AtomicI64,
    /// The wait the alignment asks for (µs, 0..=MAX_PICTURE_HOLD).
    pub hold_target_us: AtomicI64,
    /// What the last output opened scans out ([`OutputKind`] as u8, vstack#51): the input asks
    /// the library for UYVY while it is YUV. Kept while the output is down, so a flapping sink does
    /// not reconnect the input. Or [`NEVER_OPENED`]: no output has opened yet and the last open
    /// failed (vstack#67), so a receiver shared with other screens leaves it out of its format
    /// choice. One atomic, so a reader never sees the two half set (vstack#67 review).
    out_kind: AtomicU8,
    /// The screen's place in the box's wall (vstack#130); `None` = there is none to be in.
    seat: Option<Seat>,
    /// When a late picture was last left out with no newer one waiting.
    left_out: Mutex<Option<Instant>>,
    /// The buffer the output scans out, `usize::MAX` = none of the pictures yet.
    pub on_screen: AtomicUsize,
}

/// What the screen does now with the pictures that wait ([`Shared::next`]).
enum Next<F> {
    /// Show this one: it, its arrival, its due time.
    Take(F, Instant, Instant),
    /// The oldest is due then.
    At(Instant),
    /// None waits.
    Empty,
}

/// `out_kind`'s value for an output that never opened and failed: [`OutputKind::Rgb`] to
/// [`Shared::output`] (BGRX, no screen takes anything), out of a shared receiver's choice.
const NEVER_OPENED: u8 = 3;

/// What the screen takes, as the input sees it (vstack#51).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OutputKind {
    /// No output open yet, and none failed: the first connect waits a moment for one.
    Unknown = 0,
    /// XRGB8888, or no output at all: the receiver asks for BGRX.
    Rgb = 1,
    /// Packed 4:2:2: the receiver asks for UYVY.
    Yuv = 2,
}

/// How long the input's first connect waits for the output's format (an open takes
/// milliseconds): so a start connects once, in the format the screen takes.
pub const OUTPUT_WAIT: Duration = Duration::from_secs(2);

impl<F> Default for Shared<F> {
    fn default() -> Self {
        Self {
            held: Mutex::new(VecDeque::with_capacity(MAX_HELD_FRAMES + 1)),
            ready: Condvar::default(),
            video_delay_us: AtomicI64::new(NO_DELAY),
            hold_us: AtomicI64::new(0),
            hold_target_us: AtomicI64::new(0),
            out_kind: AtomicU8::new(OutputKind::Unknown as u8),
            seat: None,
            left_out: Mutex::default(),
            on_screen: AtomicUsize::new(usize::MAX),
        }
    }
}

/// An `out_kind` value as the input sees it.
fn kind_of(v: u8) -> OutputKind {
    match v {
        1 | NEVER_OPENED => OutputKind::Rgb,
        2 => OutputKind::Yuv,
        _ => OutputKind::Unknown,
    }
}

/// `now` one step of at most [`HOLD_STEP_US`] toward `target`.
pub fn slew(now: i64, target: i64) -> i64 {
    now + (target - now).clamp(-HOLD_STEP_US, HOLD_STEP_US)
}

impl<F: DelayItem> Shared<F> {
    /// With a place in the box's wall.
    pub fn seated(seat: Seat) -> Self {
        Self {
            seat: Some(seat),
            ..Self::default()
        }
    }

    /// The longest wait for a good picture after a loss of the source (vstack#148).
    pub fn return_wait(&self) -> Option<Duration> {
        self.seat.as_ref()?.return_wait()
    }

    /// What the screen shares with the ones it shows a picture together with, and its key there.
    fn returns(&self) -> (Arc<Returns>, Arc<str>) {
        match (&self.seat, self.wall()) {
            (Some(seat), Some(_)) => (seat.wall.returns.clone(), seat.key.clone()),
            _ => (Arc::default(), "".into()),
        }
    }

    /// The wall the screen is in now, and its reserve.
    pub fn wall(&self) -> Option<(&Seat, Duration)> {
        let seat = self.seat.as_ref()?;
        Some((seat, seat.reserve()?))
    }

    /// How long a frame waits for the sound now.
    pub fn hold(&self) -> Duration {
        Duration::from_micros(self.hold_us.load(Ordering::Relaxed).max(0) as u64)
    }

    /// Drop every held frame a newer due one replaces at `now`, and the oldest past
    /// [`MAX_HELD_FRAMES`] or [`MAX_HELD_BYTES`] (the newest always stays). They are counted ([`Lost`]).
    fn prune(held: &mut VecDeque<(F, Instant)>, hold: Duration, now: Instant, counters: &Counters) {
        let mut bytes: usize = held.iter().map(|(f, _)| f.bytes()).sum();
        while held.len() > 1 {
            let place = if held[1].1 + hold + held[1].0.wait() <= now {
                Lost::Overtaken
            } else if held.len() > MAX_HELD_FRAMES || bytes > MAX_HELD_BYTES {
                Lost::Full
            } else {
                break;
            };
            if let Some((f, _)) = held.pop_front() {
                bytes -= f.bytes();
            }
            counters.lose(place, 1);
        }
    }

    /// Offer a new frame that arrived `at`; frames it replaces count as dropped.
    pub fn offer(&self, frame: F, at: Instant, counters: &Counters) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.push_back((frame, at));
        Self::prune(&mut held, self.hold(), at, counters);
        drop(held);
        self.ready.notify_one();
    }

    /// Take the newest due frame, its arrival and its due time (arrival + hold), waiting up to
    /// `timeout` for one; older due frames count as dropped. Each frame taken moves the hold one
    /// step toward its target.
    pub fn take(&self, timeout: Duration, counters: &Counters) -> Option<(F, Instant, Instant)> {
        self.take_after(None, timeout, counters)
    }

    /// [`Self::take`] on a wall, whose output last refreshed at `refreshed`: a frame due before
    /// that has missed its refresh, and shown now it would make every later one miss its own
    /// too. It is left out (dropped) when a newer one waits; with none waiting, as a short
    /// reserve leaves it, once a second, so a stream late for good still shows.
    pub fn take_after(
        &self,
        refreshed: Option<Instant>,
        timeout: Duration,
        counters: &Counters,
    ) -> Option<(F, Instant, Instant)> {
        let deadline = Instant::now() + timeout;
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            let wake = match self.next(&mut held, refreshed, now, counters) {
                Next::Take(frame, at, due) => return Some((frame, at, due)),
                Next::At(due) => due.min(deadline),
                Next::Empty => deadline,
            };
            if now >= deadline {
                return None;
            }
            held = self
                .ready
                .wait_timeout(held, wake.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// What [`Self::take_after`] does with the held frames at `now`.
    fn next(
        &self,
        held: &mut VecDeque<(F, Instant)>,
        refreshed: Option<Instant>,
        now: Instant,
        counters: &Counters,
    ) -> Next<F> {
        let hold = self.hold();
        Self::prune(held, hold, now, counters);
        while let Some((f, at)) = held.front() {
            if refreshed.is_none_or(|t| *at + hold + f.wait() >= t) {
                break;
            }
            if held.len() == 1 {
                let mut last = self.left_out.lock().unwrap_or_else(|e| e.into_inner());
                if last.is_some_and(|t| now.saturating_duration_since(t).as_secs() == 0) {
                    break;
                }
                *last = Some(now);
            }
            held.pop_front();
            counters.lose(Lost::Missed, 1);
        }
        let Some(due) = held.front().map(|(f, at)| *at + hold + f.wait()) else {
            return Next::Empty;
        };
        if due > now {
            return Next::At(due);
        }
        // the oldest left after the prune is the newest due one
        let Some((frame, at)) = held.pop_front() else {
            return Next::Empty;
        };
        let next = slew(
            self.hold_us.load(Ordering::Relaxed),
            self.hold_target_us.load(Ordering::Relaxed),
        );
        self.hold_us.store(next, Ordering::Relaxed);
        counters.picture_hold_us.store(next, Ordering::Relaxed);
        Next::Take(frame, at, due)
    }

    /// Ask the picture to wait `hold` (clamped to [`MAX_PICTURE_HOLD`]); it slews there frame by
    /// frame. `true` when the target changed.
    pub fn set_hold(&self, hold: Duration) -> bool {
        let us = hold.min(MAX_PICTURE_HOLD).as_micros() as i64;
        self.hold_target_us.swap(us, Ordering::Relaxed) != us
    }

    /// Let every held frame go (the source is gone: a lent frame would keep its receiver
    /// connected while no screen takes it); the deque keeps its room.
    pub fn clear(&self) {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// What the last output opened scans out.
    pub fn output(&self) -> OutputKind {
        kind_of(self.out_kind.load(Ordering::Acquire))
    }

    /// An output opened scanning out `yuv` or not.
    pub fn output_opened(&self, yuv: bool) {
        let k = if yuv {
            OutputKind::Yuv
        } else {
            OutputKind::Rgb
        };
        self.out_kind.store(k as u8, Ordering::Release);
    }

    /// An output failed to open: with none known yet the input stops waiting (no screen takes
    /// anything, BGRX as before); a known format is kept.
    pub fn output_failed(&self) {
        let _ = self.out_kind.compare_exchange(
            OutputKind::Unknown as u8,
            NEVER_OPENED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// The output's format for a shared receiver's choice ([`live_yuv`]), and whether it is out
    /// of that choice: no output has opened yet and the last open failed (vstack#67). A format
    /// once opened is kept while the output is down, as for one screen.
    pub fn live_output(&self) -> (OutputKind, bool) {
        let v = self.out_kind.load(Ordering::Acquire);
        (kind_of(v), v == NEVER_OPENED)
    }

    /// The output's format once known, waiting up to `timeout` for the first open (or failure).
    pub fn wait_output(&self, timeout: Duration) -> OutputKind {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let k = self.output();
            if k != OutputKind::Unknown {
                return k;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.output()
    }

    /// No wait at all, at once (no source: nothing to slew across).
    pub fn reset_hold(&self, counters: &Counters) {
        self.hold_target_us.store(0, Ordering::Relaxed);
        self.hold_us.store(0, Ordering::Relaxed);
        counters.picture_hold_us.store(0, Ordering::Relaxed);
    }

    /// The output is gone (closed or failing): the delay is unknown until a frame is shown again.
    pub fn picture_lost(&self, counters: &Counters) {
        self.video_delay_us.store(NO_DELAY, Ordering::Relaxed);
        counters.picture_delay_us.store(0, Ordering::Relaxed);
    }

    /// A frame that arrived `at`, due `due` (arrival + its hold), is on screen at `now`: count
    /// it, fold in its path's delay, report its whole delay.
    pub fn presented(&self, at: Instant, due: Instant, now: Instant, counters: &Counters) {
        Counters::add(&counters.video_presented, 1);
        self.note_delay(now.saturating_duration_since(due));
        counters.picture_delay_us.store(
            now.saturating_duration_since(at).as_micros() as i64,
            Ordering::Relaxed,
        );
    }

    /// Fold one frame's delay into the smoothed one (the first frame sets it).
    pub fn note_delay(&self, delay: Duration) {
        let d = delay.as_micros() as i64;
        let old = self.video_delay_us.load(Ordering::Relaxed);
        let new = if old == NO_DELAY {
            d
        } else {
            (old as f64 + (d - old) as f64 * DELAY_WEIGHT) as i64
        };
        self.video_delay_us.store(new, Ordering::Relaxed);
    }
}

/// The exact NDI name to connect to among `found`: a configured name only itself; no name = the
/// fleet default (camera-box #1362/#1431: the strih interkom output, following `strih.lan`).
pub fn pick_source(
    configured: Option<&str>,
    found: &[DiscoveredSource],
    strih_ip: Option<IpAddr>,
    window_elapsed: bool,
) -> Option<String> {
    match configured {
        Some(name) => found
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.name.clone()),
        None => pick_preview_source(
            &resolve_followed_preview_source(found, DEFAULT_PREVIEW_SOURCE, strih_ip),
            window_elapsed,
        ),
    }
}

/// How long a `strih.lan` lookup may hold up a connect (a slow resolver must not stall it).
pub const DNS_TIMEOUT: Duration = Duration::from_secs(2);

/// A lookup thread is still out (a hung resolver): no second one is started.
static DNS_PENDING: AtomicBool = AtomicBool::new(false);

/// `strih.lan`'s address, looked up on a helper thread and given up after [`DNS_TIMEOUT`]. While
/// an earlier lookup still hangs, none is started and the name rules apply alone.
fn strih_ip() -> Option<IpAddr> {
    if DNS_PENDING.swap(true, Ordering::AcqRel) {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("vdisplay-dns".into())
        .spawn(move || {
            let ip = (STRIH_DNS_NAME, 0)
                .to_socket_addrs()
                .ok()
                .and_then(|mut a| a.next())
                .map(|a| a.ip());
            DNS_PENDING.store(false, Ordering::Release);
            let _ = tx.send(ip);
        })
        .inspect_err(|_| DNS_PENDING.store(false, Ordering::Release))
        .ok()?;
    rx.recv_timeout(DNS_TIMEOUT).ok().flatten()
}

/// What the NDI receiver asks for (vstack#51): UYVY while the output scans out packed YUV (no
/// conversion in the library, half the bytes; a source with alpha too, vstack#170), else BGRX as
/// before; the stream `video.bandwidth` picks. `converted`: the source gives in the library's own form what is not drawn here.
pub fn recv_options(video: &VideoSettings, yuv_out: bool, converted: bool) -> RecvOptions {
    RecvOptions {
        color: match (yuv_out, converted) {
            (false, _) => RecvColor::BgrxBgra,
            (true, false) => RecvColor::UyvyUyva,
            (true, true) => RecvColor::UyvyBgra,
        },
        bandwidth: match video.bandwidth {
            VideoBandwidth::Full => RecvBandwidth::Highest,
            VideoBandwidth::Preview => RecvBandwidth::Lowest,
        },
        library: NdiLibrary::Nstack,
    }
}

/// Gives up within a second once `running` clears.
fn connect<'a>(
    library: &'a NdiLibraryChoice,
    configured: Option<&str>,
    options: RecvOptions,
    running: &AtomicBool,
) -> anyhow::Result<Receiver<'a>> {
    let ip = if configured.is_none() {
        strih_ip()
    } else {
        None
    };
    let (secs, label) = match configured {
        Some(n) => (FIND_NAMED_SECS, n.to_string()),
        None => (
            FIND_DEFAULT_SECS,
            format!("the fleet default ({DEFAULT_PREVIEW_SOURCE})"),
        ),
    };
    library.connect(
        secs,
        &label,
        options,
        || running.load(Ordering::Relaxed),
        |found, elapsed| pick_source(configured, found, ip, elapsed),
    )
}

/// A picture as a receiver hands it to a screen (vstack#67): the library's buffer itself when one
/// screen shows the source (no allocation per frame, as before), shared by an `Arc` (one small
/// allocation per frame, never a copy) when several do; the library gets it back after the last.
pub enum Frame<T = HeldVideo> {
    One(T),
    Shared(Arc<T>),
}

impl<T> Frame<T> {
    /// Hand `frame` to `n` screens through `put(i, frame)`, one each, in order.
    pub fn deal(frame: T, n: usize, mut put: impl FnMut(usize, Frame<T>)) {
        if n == 1 {
            put(0, Frame::One(frame));
            return;
        }
        let a = Arc::new(frame);
        for i in 0..n {
            put(i, Frame::Shared(a.clone()));
        }
    }

    pub fn get(&self) -> &T {
        match self {
            Frame::One(f) => f,
            Frame::Shared(f) => f,
        }
    }
}

impl<T: VideoFrame> VideoFrame for Frame<T> {
    fn stamp(&self) -> i64 {
        self.get().stamp()
    }
    fn fourcc(&self) -> u32 {
        self.get().fourcc()
    }
    fn picture(&self) -> Picture<'_> {
        self.get().picture()
    }
}

/// One screen as a receiver feeds it: its own config, its picture's mailbox and delay line, its
/// sound queue and counters (vstack#67).
pub struct Sink<F = Frame> {
    pub key: String,
    /// Which receiver it is given to and which one it shows ([`Owner`]).
    pub owner: Owner,
    pub config: watch::Receiver<ScreenConfig>,
    pub shared: Arc<Shared>,
    pub arrivals: Arc<Mailbox<F>>,
    pub queue: Arc<Queue>,
    pub counters: Arc<Counters>,
}

/// Which receiver a screen is given to and which one shows on it now ([`assign`], [`join`],
/// [`leave`]); 0 = none. The supervisor gives a screen to a receiver ([`assign`]): it alone
/// knows the assignment, so a screen moved away and back before its receiver looked is still
/// that receiver's. A receiver hands a picture or sound to a screen, joins it or leaves it only
/// under this lock, so the check and the step are one: a screen given to another receiver is
/// never written into nor cleared by the one it left (vstack#67 review). Lock order: this, then
/// the screen's mailbox, delay line or sound queue.
#[derive(Default)]
pub struct Owner(Mutex<OwnerState>);

#[derive(Default, Clone, Copy)]
struct OwnerState {
    /// The receiver the supervisor gave the screen to.
    assigned: u64,
    /// The receiver whose source the screen shows (its counters name it).
    shown: u64,
    /// How many times a receiver took the screen up (vstack#67 review 4): a receiver's own
    /// state for the screen (its sound path) is stale when this moved past what it saw, whichever
    /// step (picture or sound) took the screen up.
    taken: u64,
}

impl Owner {
    /// The receiver the screen is given to.
    pub fn assigned(&self) -> u64 {
        self.lock().assigned
    }

    /// How many times a receiver took the screen up ([`OwnerState::taken`]).
    fn taken(&self) -> u64 {
        self.lock().taken
    }

    /// The receiver whose source the screen shows now.
    pub fn shown(&self) -> u64 {
        self.lock().shown
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, OwnerState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The screens a receiver feeds now, set by the supervisor; `generation` moves on every change,
/// so the receiver reads the list (an allocation) only when it changed, never per frame.
#[derive(Default)]
pub struct Sinks {
    generation: std::sync::atomic::AtomicU64,
    list: Mutex<Vec<Arc<Sink>>>,
}

impl Sinks {
    pub fn set(&self, sinks: Vec<Arc<Sink>>) {
        let mut l = self.list.lock().unwrap_or_else(|e| e.into_inner());
        *l = sinks;
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// The generation and the screens, read together.
    pub fn get(&self) -> (u64, Vec<Arc<Sink>>) {
        let l = self.list.lock().unwrap_or_else(|e| e.into_inner());
        (self.generation(), l.clone())
    }
}

/// What a receiver keeps per screen it feeds: its sound path (gain, limiter, alignment) and the
/// sound config it was built from.
struct Fed<F = Frame> {
    sink: Arc<Sink<F>>,
    cfg_rx: watch::Receiver<ScreenConfig>,
    audio: AudioPath,
    current: ScreenConfig,
    /// The screen's [`OwnerState::taken`] when `audio` was built for it.
    seen: u64,
}

impl<F> Fed<F> {
    fn new(sink: Arc<Sink<F>>, now: Instant) -> Self {
        let mut cfg_rx = sink.config.clone();
        let current = cfg_rx.borrow_and_update().clone();
        // a path built now is fresh for the screen as it is taken now
        let seen = sink.owner.taken();
        Self {
            audio: AudioPath::new(current.audio.clone(), now),
            sink,
            cfg_rx,
            current,
            seen,
        }
    }
}

/// Under the screen's owner lock: when the screen is given to receiver `id`, show it as `id`'s
/// (on the first step: what another receiver left goes, the counters name `show`'s source),
/// then run `step` with the screen's take-up count ([`OwnerState::taken`]): a caller whose own
/// state for the screen (its sound path) was built at another count rebuilds it; `None` when
/// the screen is another's.
fn feeding<F, R>(
    id: u64,
    sink: &Sink<F>,
    show: &Show<'_>,
    step: impl FnOnce(u64) -> R,
) -> Option<R> {
    let mut owner = sink.owner.lock();
    if owner.assigned != id {
        return None;
    }
    if owner.shown != id {
        owner.taken += 1;
        if owner.shown != 0 {
            // the receiver it left had not left it yet: its pictures and measurements go
            reset(sink);
        }
        owner.shown = id;
        sink.counters
            .set_receive(Some((show.options.color.name(), show.bandwidth)));
        sink.counters.set_source(Some(show.source.to_string()));
        // a new source sends its own frame sizes: the floor is built from its own
        sink.queue.forget_sizes();
    }
    Some(step(owner.taken))
}

/// A screen this receiver feeds, from a connected source: when it is given to `id`, its
/// counters name the source. A screen given to another receiver is left alone.
pub fn join<F>(
    id: u64,
    sink: &Sink<F>,
    source: &str,
    options: RecvOptions,
    bandwidth: VideoBandwidth,
) {
    let show = Show {
        source,
        options,
        bandwidth,
    };
    feeding(id, sink, &show, |_| ());
}

/// A screen this receiver no longer shows (a lost source, another source picked, the screen
/// gone): nothing of it stays measured. A screen another receiver shows meanwhile is left alone;
/// the assignment is the supervisor's and stays.
pub fn leave<F>(id: u64, sink: &Sink<F>) {
    let mut owner = sink.owner.lock();
    if owner.shown != id {
        return;
    }
    owner.shown = 0;
    reset(sink);
}

/// Nothing of the source the screen showed stays (the owner lock is held).
fn reset<F>(sink: &Sink<F>) {
    let c = &sink.counters;
    c.set_source(None);
    c.set_receive(None);
    c.set_ndi_frame(None);
    // the old source's frames go with it (a lent buffer holds its receiver open)
    sink.arrivals.clear();
    sink.shared.clear();
    // and its queued sound: none of it plays before the next source's (the floor's sizes too)
    sink.queue.clear();
    // Nothing is measured without a source: the status shows no stale offset or reduction,
    // and the picture of the next source waits for nothing until its sound is measured.
    sink.shared.reset_hold(c);
    c.sound_delay_us.store(0, Ordering::Relaxed);
    c.sound_rate_mppm.store(0, Ordering::Relaxed);
    c.av_offset_us.store(0, Ordering::Relaxed);
    c.limiter_reduction_mdb.store(0, Ordering::Relaxed);
}

/// From the screens fed to the screens to feed: which fed ones leave (their indices, ascending)
/// and which join. The others are untouched (they play on).
pub fn changes<T>(fed: &[Arc<T>], now: &[Arc<T>]) -> (Vec<usize>, Vec<Arc<T>>) {
    let left = (0..fed.len())
        .filter(|&i| !now.iter().any(|s| Arc::ptr_eq(s, &fed[i])))
        .collect();
    let joined = now
        .iter()
        .filter(|s| !fed.iter().any(|f| Arc::ptr_eq(f, s)))
        .cloned()
        .collect();
    (left, joined)
}

/// What a receiver shows on a screen it feeds: the source connected and how it is received.
#[derive(Debug, Clone, Copy)]
pub struct Show<'a> {
    pub source: &'a str,
    pub options: RecvOptions,
    pub bandwidth: VideoBandwidth,
}

/// The supervisor gives `sink` to receiver `id` (vstack#67 review): it alone knows which
/// receiver feeds which screen.
pub fn assign<F>(sink: &Sink<F>, id: u64) {
    sink.owner.lock().assigned = id;
}

/// Hand a picture to the screens of `sinks` given to receiver `id`: one lent buffer, shared by
/// an `Arc` when several show it, never a copy, and no allocation for one screen. The check and
/// the put are one step under each screen's owner lock: a screen given to another receiver
/// gets nothing (a stale count only means a share that drops).
pub fn deliver_video<'a, T: VideoFrame + 'a>(
    id: u64,
    sinks: impl Iterator<Item = &'a Sink<Frame<T>>> + Clone,
    show: &Show<'_>,
    frame: T,
    at: Instant,
) {
    let n = sinks.clone().filter(|s| s.owner.assigned() == id).count();
    let mut to = sinks.filter(|s| s.owner.assigned() == id);
    Frame::deal(frame, n, |_, one| {
        let Some(s) = to.next() else {
            return;
        };
        feeding(id, s, show, |_| {
            Counters::add(&s.counters.video_received, 1);
            // the source's frame size, for the status (one other than the output's is a scaled
            // draw): noted under the owner lock, so a reset never leaves a stale one
            let p = one.picture();
            s.counters.set_ndi_frame(Some((p.width, p.height)));
            let wall = s.config.borrow().video.wall_reserve_ms.is_some();
            let room = if wall { WALL_ROOM } else { 1 };
            s.arrivals.put_within(room, one, at, &s.counters);
        });
    });
}

/// Hand a sound frame to each screen of `fed` given to receiver `id`, through its own sound
/// path, the check and the push one step under its owner lock; the last one takes the frame
/// itself (one screen copies nothing).
fn deliver_audio<F>(id: u64, fed: &mut [Fed<F>], show: &Show<'_>, a: ReceivedAudio, at: Instant) {
    // The sound path runs under the owner lock: only `assign` (the supervisor, on a PUT) waits
    // on it, for microseconds, while the gain, the limiter and a queue push run.
    let push = |f: &mut Fed<F>, one: ReceivedAudio| {
        let (sink, audio, cfg, seen) = (&f.sink, &mut f.audio, &f.current.audio, &mut f.seen);
        feeding(id, sink, show, |taken| {
            if taken != *seen {
                // taken (back) up since this path was built: its alignment and limiter state
                // are stale, whether a picture or a sound took it up
                *audio = AudioPath::new(cfg.clone(), at);
                *seen = taken;
            }
            audio.on_audio(one, at, &sink.queue, &sink.counters, &sink.shared)
        });
    };
    // each screen gets a copy once the next one is found, the last one the frame itself
    let mut prev: Option<&mut Fed<F>> = None;
    for f in fed.iter_mut() {
        if f.sink.owner.assigned() != id {
            continue;
        }
        if let Some(p) = prev.replace(f) {
            push(p, a.clone());
        }
    }
    if let Some(p) = prev {
        push(p, a);
    }
}

/// Count a pause in the source's sound on each screen given to receiver `id` that plays it;
/// whether there is one.
fn count_pause<F>(id: u64, fed: &[Fed<F>], cause: Cause) -> bool {
    let mut heard = false;
    for f in fed {
        if f.sink.owner.assigned() != id || f.current.audio.source != AudioSource::Ndi {
            continue;
        }
        heard = true;
        let c = &f.sink.counters;
        if matches!(cause, Cause::Sender | Cause::Both) {
            Counters::add(&c.audio_pauses_sender, 1);
        }
        if matches!(cause, Cause::Way | Cause::Both) {
            Counters::add(&c.audio_pauses_way, 1);
        }
    }
    heard
}

/// The source sends pictures but no sound: the screens given to receiver `id` wait for
/// nothing; a screen given to another keeps its wait.
fn quiet<F>(id: u64, fed: &[Fed<F>], show: &Show<'_>) {
    for f in fed {
        feeding(id, &f.sink, show, |_| {
            no_sound(&f.sink.shared, &f.sink.counters)
        });
    }
}

/// The format a running receiver should take (vstack#67 review): `outs` = each fed screen's
/// output kind and whether it is out of the choice ([`Shared::live_output`]); `current` =
/// whether it takes YUV now. A screen still opening (Unknown) keeps the current format, so a
/// screen joining never reconnects the ones playing; with no screen in the choice it is kept
/// too; else YUV only when every screen in the choice takes it.
pub fn live_yuv(current: bool, outs: impl IntoIterator<Item = (OutputKind, bool)>) -> bool {
    // folded, no list: it runs on every capture (vstack#67 review)
    let (mut any, mut every_yuv) = (false, true);
    for (k, out) in outs {
        if out {
            continue;
        }
        if k == OutputKind::Unknown {
            return current;
        }
        any = true;
        every_yuv &= k == OutputKind::Yuv;
    }
    if !any {
        return current;
    }
    every_yuv
}

/// The format a receiver's first connect takes: the screens' outputs waited for up to `wait` in
/// all ([`Shared::wait_output`]), YUV only when every one in the choice takes it
/// ([`live_yuv`] from BGRX). One RGB screen in the choice settles it: the rest are not waited
/// for (vstack#67 review: n screens could hold the connect n x `wait`).
pub fn first_yuv<'a, F: DelayItem + 'a>(
    screens: impl IntoIterator<Item = &'a Shared<F>>,
    wait: Duration,
) -> bool {
    let mut outs = Vec::new();
    // one wait for them all: a screen still opening after it is not waited for again
    let deadline = Instant::now() + wait;
    for s in screens {
        s.wait_output(deadline.saturating_duration_since(Instant::now()));
        let out = s.live_output();
        if out == (OutputKind::Rgb, false) {
            return false;
        }
        outs.push(out);
    }
    live_yuv(false, outs)
}

/// One receiver's thread (vstack#67): connect to `video`'s source and stream, hand each picture
/// to every screen in `sinks` (one lent buffer, no copy) and the sound to each screen's own
/// queue; follow `sinks` live; reconnect on silence or a format change. Ends when `running`
/// clears. `library` says whether the library can be used.
pub fn run_feed(
    id: u64,
    video: VideoSettings,
    library: &NdiLibraryChoice,
    sinks: Arc<Sinks>,
    connected_to: Arc<Mutex<Option<String>>>,
    running: Arc<AtomicBool>,
) {
    let mut warned = None;
    // across reconnects: a source that flaps must not log more than one line per period
    let mut pauses = PauseLog::new(Kind::Sound);
    let mut picture_pauses = PauseLog::new(Kind::Pictures);
    let source = video.ndi_source.clone();
    // stays as long as this feed runs. Should another source take the place of the default one, or this one
    // send whole pictures again, the library only converts what it need not
    let mut converted = false;
    while running.load(Ordering::Relaxed) {
        let (_, first) = sinks.get();
        if first.is_empty() {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        // the first connect waits for the screens' formats, so a start connects once
        let yuv = first_yuv(first.iter().map(|s| &*s.shared), OUTPUT_WAIT);
        if !running.load(Ordering::Relaxed) {
            return;
        }
        start(library);
        let options = recv_options(&video, yuv, converted);
        let mut receiver = match connect(library, source.as_deref(), options, &running) {
            Ok(receiver) => receiver,
            Err(_) if !running.load(Ordering::Relaxed) => return,
            Err(e) => {
                let msg = format!("{e:#}");
                // what is wrong with the library is in the log already
                if library.problem().is_none() && warned.as_ref() != Some(&msg) {
                    tracing::warn!("input: {msg}; retrying");
                    warned = Some(msg);
                }
                std::thread::sleep(RETRY);
                continue;
            }
        };
        warned = None;
        let name = receiver.ndi.source_name().to_string();
        tracing::info!(
            "input: connected to {name} ({}, {} stream, {})",
            options.color.name(),
            video.bandwidth.name(),
            options.library.name()
        );
        *connected_to.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.clone());
        let show = Show {
            source: &name,
            options,
            bandwidth: video.bandwidth,
        };
        let connected = Instant::now();
        let (mut generation, list) = sinks.get();
        let mut fed: Vec<Fed> = list
            .into_iter()
            .map(|s| {
                join(id, &s, &name, options, video.bandwidth);
                Fed::new(s, Instant::now())
            })
            .collect();
        let mut last_frame = Instant::now();
        let mut last_audio = Instant::now();
        // of this connection: the time without one is no pause
        let mut arrivals = Arrivals::default();
        let mut picture_arrivals = Arrivals::default();
        let mut picture_length = PictureLength::default();
        while running.load(Ordering::Relaxed) {
            if sinks.generation() != generation {
                let (g, now_list) = sinks.get();
                generation = g;
                // the screens that left go dark, the new ones join; the others play on
                let feeding: Vec<Arc<Sink>> = fed.iter().map(|f| f.sink.clone()).collect();
                let (left, joined) = changes(&feeding, &now_list);
                for i in left.into_iter().rev() {
                    leave(id, &fed.remove(i).sink);
                }
                for s in joined {
                    join(id, &s, &name, options, video.bandwidth);
                    fed.push(Fed::new(s, Instant::now()));
                }
            }
            for f in &mut fed {
                if f.cfg_rx.has_changed().unwrap_or(false) {
                    let now = f.cfg_rx.borrow_and_update().clone();
                    // Only a change of the sound's own settings rebuilds its processor (a
                    // picture-only PUT must not reset the limiter mid-reduction).
                    if f.current.reconfigures_sound(&now) {
                        f.audio.set_config(now.audio.clone());
                    }
                    f.current = now;
                }
            }
            if fed.is_empty() {
                tracing::info!("input: {name} feeds no screen, closing");
                break;
            }
            let rx = &mut receiver.ndi;
            let current = rx.options() == recv_options(&video, true, converted);
            let want = recv_options(
                &video,
                live_yuv(current, fed.iter().map(|f| f.sink.shared.live_output())),
                converted,
            );
            if want != rx.options() {
                // the outputs opened in another format: ask the library for the one they scan out
                tracing::info!(
                    "input: the outputs now take {}, reconnecting",
                    want.color.name()
                );
                break;
            }
            if silent(last_audio, Instant::now()) {
                // pictures but no sound: nothing for the picture to wait for
                quiet(id, &fed, &show);
            }
            if silent(last_frame, Instant::now()) {
                tracing::warn!("input: {name} silent for {SOURCE_SILENT:?}, reconnecting");
                break;
            }
            for log in [&mut pauses, &mut picture_pauses] {
                if let Some(line) = log.to_log(Instant::now()) {
                    tracing::warn!("{line}");
                }
            }
            // held: the picture is drawn from the library's buffer, no copy (vstack#51)
            let got = match rx.capture_held(40) {
                Ok(g) => g,
                Err(e) => {
                    tracing::warn!("input: capture failed: {e:#}, reconnecting");
                    if connected.elapsed() < STABLE {
                        // A source that fails right after connecting is retried like a failed
                        // connect, not in a tight loop.
                        std::thread::sleep(RETRY);
                    }
                    break;
                }
            };
            if let Some(what) = receiver.ndi.refused() {
                tracing::info!(
                    "input: {name} gives {what}: asking for whole UYVY pictures, reconnecting"
                );
                converted = true;
                break;
            }
            receiver.goes_on(matches!(got, Some(Held::Video(_))));
            match got {
                Some(Held::Video(frame)) => {
                    last_frame = Instant::now();
                    let stamp = frame.timestamp_100ns();
                    if let Some(length) = picture_length.of(frame.duration(), stamp) {
                        let dropped = receiver.ndi.dropped_video_frames();
                        if let Some(p) = picture_arrivals.note(length, stamp, last_frame, dropped) {
                            picture_pauses.note(p);
                        }
                    }
                    // one buffer for every screen (vstack#67): each drawer gives its share
                    // back at once, the library gets it after the last; only to the screens this
                    // receiver still feeds (a moved one is another's)
                    deliver_video(id, fed.iter().map(|f| &*f.sink), &show, frame, last_frame);
                }
                Some(Held::Audio(a)) => {
                    last_frame = Instant::now();
                    last_audio = last_frame;
                    let length = sound_length(a.samples_per_channel, a.sample_rate);
                    let dropped = receiver.ndi.dropped_audio_frames();
                    if let Some(p) = arrivals.note(length, a.timestamp_100ns, last_frame, dropped) {
                        if count_pause(id, &fed, p.cause()) {
                            pauses.note(p);
                        }
                    }
                    deliver_audio(id, &mut fed, &show, a, last_frame);
                }
                None => {}
            }
        }
        *connected_to.lock().unwrap_or_else(|e| e.into_inner()) = None;
        for f in &fed {
            leave(id, &f.sink);
        }
    }
}

/// How often the console's mode is checked again while a picture is out.
pub const CONSOLE_CHECK: Duration = Duration::from_secs(5);

/// Put the console in graphics mode (if it is not), log what changed, keep the status's error.
fn keep_console_hidden(console: &mut crate::console::Console, counters: &Counters) {
    let (line, error) = console.report(crate::console::hide());
    match line {
        Some((true, l)) => tracing::warn!("{l}"),
        Some((false, l)) => tracing::info!("{l}"),
        None => {}
    }
    *counters
        .console_error
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = error;
}

/// The video thread: open the configured output; per open a drawer thread draws each arriving
/// frame into a free output buffer and hands it to the delay line ([`draw_frames`], vstack#51),
/// and this thread flips the newest due one in on vblank; reopen on an output change or a failure.
pub fn run_video(
    connector: String,
    config: watch::Receiver<ScreenConfig>,
    shared: Arc<Shared>,
    arrivals: Arc<Mailbox<Frame>>,
    counters: Arc<Counters>,
    running: Arc<AtomicBool>,
) {
    let mut warned: Option<String> = None;
    let mut console = crate::console::Console::default();
    while running.load(Ordering::Relaxed) {
        // Before every open (the start, a reopen, each retry) and every CONSOLE_CHECK while
        // showing: the console never shows while no picture is out, also after this process.
        keep_console_hidden(&mut console, &counters);
        let want: ScreenConfig = config.borrow().clone();
        let (out, note) = match KmsOutput::open(&want.output, want.video.part, &connector) {
            Ok(o) => o,
            Err(e) => {
                shared.picture_lost(&counters);
                shared.output_failed();
                let msg = format!("{e:#}");
                if warned.as_deref() != Some(msg.as_str()) {
                    tracing::warn!("video: {msg}; retrying every {RETRY:?}");
                    counters.set_output_problem(Some(msg.clone()));
                    warned = Some(msg);
                }
                std::thread::sleep(RETRY);
                continue;
            }
        };
        warned = None;
        if let Some(note) = &note {
            tracing::warn!("video: {note}");
        }
        counters.set_output_problem(note);
        let format = out.format();
        shared.output_opened(format.is_yuv());
        counters.set_output_format(Some(format.name()));
        counters.set_output(Some(out.label.clone()));
        let pool = Pool::new(out.buffer_count(), pool_max(out.buffer_bytes()));
        tracing::info!(
            "video: drawing on arrival into up to {} buffers of {} bytes",
            pool.max(),
            out.buffer_bytes()
        );
        // a drawn buffer left from the last output is not this one's
        shared.clear();
        shared.on_screen.store(usize::MAX, Ordering::Release);
        let stop = AtomicBool::new(false);
        // the screen's log span (vstack#67) goes with the drawer
        let span = tracing::Span::current();
        let on_screen = std::thread::scope(|s| {
            let drawer = std::thread::Builder::new()
                .name("vdisplay-draw".into())
                .spawn_scoped(s, || {
                    let _entered = span.enter();
                    draw_frames(&out, &pool, &arrivals, &shared, &counters, &stop);
                });
            if let Err(e) = drawer {
                tracing::warn!("video: starting the drawer: {e}; reopening in {RETRY:?}");
                std::thread::sleep(RETRY);
                return None;
            }
            let (failed, on_screen) = flip_frames(
                &out,
                out.buffer_bytes(),
                &pool,
                &want,
                &config,
                &shared,
                &counters,
                &running,
                &mut console,
            );
            stop.store(true, Ordering::Relaxed);
            arrivals.wake();
            if failed {
                std::thread::sleep(RETRY);
            }
            on_screen
        });
        // the drawer is joined: the buffer still scanned out may go back to the pool now
        drop(on_screen);
        // the drawer is joined: what it drew for this output goes before the output does
        shared.clear();
        // Reopened (a failure, a picture change) or stopping: the old output's delay no longer
        // holds until a frame is shown on the new one.
        shared.picture_lost(&counters);
        counters.set_output_format(None);
        counters.set_output(None);
        counters.set_output_problem(None);
    }
}

/// The SCHED_FIFO priority of the flips (vstack#213): a flip has a few ms between the moment its
/// picture is due and the refresh, and a camera's JPEG XS encoder holds a core for 13. So they run
/// one ahead of it and behind the intercom's sound (10), the painter, dsync and the capture. The
/// flip thread sleeps between them and used 0.6 % of a core on cam3.
pub const FLIP_FIFO_PRIORITY: i32 = rig_core::affinity::JXS_ENCODER_FIFO_PRIORITY + 1;

/// [`FLIP_FIFO_PRIORITY`] for the calling thread until the value drops; refused, the flips run at
/// the unit's nice. The log says once which of the two it is.
fn ahead_of_the_encoder() -> Option<rig_core::affinity::FifoWhile> {
    static SAID: std::sync::Once = std::sync::Once::new();
    let held = rig_core::affinity::FifoWhile::new(FLIP_FIFO_PRIORITY);
    SAID.call_once(|| match held {
        Some(_) => tracing::info!("video: the flips run at SCHED_FIFO {FLIP_FIFO_PRIORITY}"),
        None => tracing::warn!(
            "video: SCHED_FIFO {FLIP_FIFO_PRIORITY} refused for the flips (needs CAP_SYS_NICE); \
             beside a capture they may miss their refresh"
        ),
    });
    held
}

/// The flip side of one open: take the newest due drawn buffer, flip it in, count it presented;
/// the buffer it replaces on screen goes back to the pool. Returns on a stop or a picture change
/// (`false`) or a failed flip (`true`: the caller waits [`RETRY`] and reopens), with the buffer
/// still scanned out: the caller frees it only after the drawer joined, so the drawer never
/// draws into what the output shows.
#[allow(clippy::too_many_arguments)]
pub fn flip_frames(
    out: &impl Screen,
    buffer_bytes: usize,
    pool: &Arc<Pool>,
    want: &ScreenConfig,
    config: &watch::Receiver<ScreenConfig>,
    shared: &Shared,
    counters: &Counters,
    running: &AtomicBool,
    console: &mut crate::console::Console,
) -> (bool, Option<Drawn>) {
    let _ahead = ahead_of_the_encoder();
    let mut last_console = Instant::now();
    // the open scans buffer 0 out (cleared): it is free once another is on screen
    let mut on_screen = Some(Drawn::on_screen(buffer_bytes, pool));
    while running.load(Ordering::Relaxed) && !want.reconfigures_picture(&config.borrow()) {
        if last_console.elapsed() >= CONSOLE_CHECK {
            // getty's restart (a logout on tty1) puts its VT back in text mode meanwhile
            keep_console_hidden(console, counters);
            last_console = Instant::now();
        }
        let refreshed = shared.wall().and(out.refresh()).map(|r| r.0);
        let wait = Duration::from_millis(200);
        let Some((drawn, at, due)) = shared.take_after(refreshed, wait, counters) else {
            continue;
        };
        if !drawn.is_of(pool) {
            continue;
        }
        match out.flip_to(drawn.idx) {
            Ok(()) => {
                counters.note_draw(drawn.draw);
                shared.presented(at, due, Instant::now(), counters);
                if let (Some((seat, _)), Some((t, period))) = (shared.wall(), out.refresh()) {
                    let apart = seat.wall.shown(&seat.key, drawn.stamp, t, period);
                    Counters::add(&counters.wall_apart, apart.into());
                }
                // the one it replaced is no longer scanned out: back to the pool
                shared.on_screen.store(drawn.idx, Ordering::Release);
                on_screen = Some(drawn);
            }
            Err(e) => {
                counters.lose(Lost::Flip, 1);
                tracing::warn!("video: {}: {e:#}; reopening in {RETRY:?}", out.label());
                return (true, on_screen);
            }
        }
    }
    (false, on_screen)
}

/// The drawer of one open: each arriving frame drawn into a free output buffer ([`Drawer`]),
/// its lent buffer given back at once, the drawn buffer handed to the delay line. Returns on
/// `stop`.
pub fn draw_frames<F: VideoFrame>(
    out: &impl Canvas,
    pool: &Arc<Pool>,
    arrivals: &Mailbox<F>,
    shared: &Shared,
    counters: &Counters,
    stop: &AtomicBool,
) {
    let mut drawer = Drawer::default();
    let mut comeback = Comeback::default();
    let mut fade = Fade::default();
    while !stop.load(Ordering::Relaxed) {
        let got = arrivals.take(comeback.pause());
        let now = got.as_ref().map_or_else(Instant::now, |g| g.1);
        if comeback.lost(now, || shared.returns()) {
            // nothing plays: the slow read costs no picture
            if !out.read(shared.on_screen.load(Ordering::Acquire), &mut fade.kept) {
                fade.kept.clear();
            }
            tracing::info!("video: no picture for {LOST:?}, the last one stays");
        }
        let Some((frame, at)) = got else {
            if let Some((Step::Mix(share), lead)) = comeback.still(now) {
                fade.share = share;
                if let Some(mut drawn) = drawer.mix(out, pool, &fade, lead, counters) {
                    drawn.wait = shared.wall().map_or(Duration::ZERO, |_| lead);
                    shared.offer(drawn, now, counters);
                }
            }
            continue;
        };
        let mut stamp = frame.stamp();
        if shared.wall().is_some() && shared.hold_us.load(Ordering::Relaxed) != 0 {
            // it played with sound before: a wall's picture waits for nothing else
            shared.reset_hold(counters);
        }
        let due = match shared.wall() {
            Some((seat, reserve)) => match seat.due(stamp, at, reserve, counters) {
                Some((due, shared)) => {
                    stamp = shared;
                    Some(due)
                }
                None => continue,
            },
            None => None,
        };
        let step = comeback.step(at, due.unwrap_or(at), shared.return_wait(), || {
            let fourcc = frame.fourcc();
            !is_black(fourcc, out.shown(fourcc, frame.picture()))
        });
        if step == Step::LeaveOut {
            *counters.left_out.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        if let Some(news) = comeback.news(step) {
            tracing::info!("video: the source is back, {news}");
        }
        // what is left of its wait now: a frame that is late already is drawn at once
        let left = due.map_or_else(
            || shared.hold(),
            |due| due.saturating_duration_since(Instant::now()),
        );
        let drawn = if step == Step::Show {
            drawer.draw(out, pool, frame, left, counters)
        } else if drawer.aside(out, frame, &mut fade.live, counters).is_none() {
            None
        } else if let Step::Mix(share) = step {
            fade.share = share;
            drawer.mix(out, pool, &fade, left, counters)
        } else {
            None
        };
        if let Some(mut drawn) = drawn {
            drawn.stamp = stamp;
            drawn.wait = due.map_or(Duration::ZERO, |due| due.saturating_duration_since(at));
            // ready only after its due time: the wall's reserve did not cover its way here
            let late = due.is_some_and(|due| due.checked_duration_since(Instant::now()).is_none());
            Counters::add(&counters.wall_late, late.into());
            shared.offer(drawn, at, counters);
        }
    }
}

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "wall_sim_tests.rs"]
mod wall_sim_tests;
