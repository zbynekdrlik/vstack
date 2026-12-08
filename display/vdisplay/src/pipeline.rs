//! The threads between the NDI source and the outputs (vstack#51). One NDI connection carries
//! picture and sound, so both come from the same source by construction. The input thread hands
//! the newest picture to the video thread (a frame not yet shown is replaced, never queued behind)
//! and the sound to the audio queue, moved to play with the picture. The video thread presents
//! on vblank and measures each frame's arrival-to-screen delay, which the sound is aligned to.

use crate::audio::{self, Queue};
use crate::config::{AudioSettings, AudioSource, AudioSync, Config};
use crate::counters::Counters;
use crate::kms::{drawable, KmsOutput, Picture};
use crate::limiter::Processor;
use av_ndi::ndi::{NdiReceiver, Received, ReceivedAudio, ReceivedFrame};
use av_ndi::preview_source::{
    pick_preview_source, resolve_followed_preview_source, DiscoveredSource, DEFAULT_PREVIEW_SOURCE,
    STRIH_DNS_NAME,
};
use std::collections::VecDeque;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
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
    /// The out-of-tolerance side seen on the last frames (`true` = late) and how many in a row.
    streak: Option<(bool, u32)>,
}

impl AudioPath {
    pub fn new(cfg: AudioSettings, now: Instant) -> Self {
        Self {
            cfg,
            processor: None,
            last_reduction: now,
            streak: None,
        }
    }

    /// A new audio config: the next frame builds its processor from it.
    pub fn set_config(&mut self, cfg: AudioSettings) {
        self.cfg = cfg;
        self.processor = None;
    }

    /// Take one NDI audio frame: nothing unless the sound's source is NDI. `picture` carries
    /// the picture's measured path and its hold, which the alignment moves.
    pub fn on_audio(
        &mut self,
        mut a: ReceivedAudio,
        now: Instant,
        queue: &Queue,
        counters: &Counters,
        picture: &Shared,
    ) {
        if self.cfg.source != AudioSource::Ndi {
            set_hold(picture, counters, Duration::ZERO);
            return;
        }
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
        queue.push(
            &a.interleaved_f32,
            a.channels as usize,
            a.sample_rate,
            counters,
        );
        Counters::add(&counters.audio_frames, 1);
        let ch = queue.channels.load(Ordering::Relaxed) as usize;
        if ch == 0 {
            // No device playing: no sound to wait for, nothing to align.
            counters.sound_delay_us.store(0, Ordering::Relaxed);
            counters.av_offset_us.store(0, Ordering::Relaxed);
            set_hold(picture, counters, Duration::ZERO);
            self.streak = None;
            return;
        }
        let audio_us = audio::audio_delay_us(queue);
        counters.sound_delay_us.store(audio_us, Ordering::Relaxed);
        let path_us = picture.video_delay_us.load(Ordering::Relaxed);
        if path_us == NO_DELAY {
            // No picture on screen: nothing to compare, the sound plays as it comes.
            counters.av_offset_us.store(0, Ordering::Relaxed);
            self.streak = None;
            return;
        }
        let hold_us = picture.hold_us.load(Ordering::Relaxed);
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
        let late = audio_us >= path_us + hold_us;
        self.streak = if m.is_keep(hold_us) {
            None
        } else {
            match self.streak {
                Some((side, n)) if side == late => Some((side, n + 1)),
                _ => Some((late, 1)),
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
            if set_hold(picture, counters, Duration::from_micros(m.hold_us as u64)) {
                moved = true;
                tracing::info!(
                    "sync: the picture waits {} -> {} ms (sound {} ms, picture path {} ms, {:?})",
                    hold_us / 1000,
                    picture.hold_us.load(Ordering::Relaxed) / 1000,
                    audio_us / 1000,
                    path_us / 1000,
                    cfg.sync
                );
            }
            if moved {
                Counters::add(&counters.av_corrections, 1);
            }
            self.streak = None;
        }
        let audio_us = audio::audio_delay_us(queue);
        counters.sound_delay_us.store(audio_us, Ordering::Relaxed);
        counters.av_offset_us.store(
            audio_us - path_us - picture.hold_us.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
    }
}

/// `n` interleaved samples of `ch` channels at `rate` as µs.
fn samples_us(n: usize, rate: u32, ch: usize) -> i64 {
    if rate == 0 || ch == 0 {
        return 0;
    }
    (n as u64 / ch as u64 * 1_000_000 / rate as u64) as i64
}

/// Set the picture's hold and mirror it into the status; `true` when it changed.
fn set_hold(picture: &Shared, counters: &Counters, hold: Duration) -> bool {
    let changed = picture.set_hold(hold);
    counters
        .picture_hold_us
        .store(picture.hold_us.load(Ordering::Relaxed), Ordering::Relaxed);
    changed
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
    let early = path_us + hold - audio_us;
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
/// The most frames held for that wait (300 ms at 60 fps is 18; ~8 MB each at 1080p BGRX).
pub const MAX_HELD_FRAMES: usize = 20;

/// The pictures waiting for the screen, the picture's hold (how long it waits for the sound)
/// and its measured delay.
pub struct Shared {
    /// Frames by arrival, oldest first. A frame is due at its arrival + the hold; the screen
    /// takes the newest due one and the older due ones are dropped (newest wins). With no hold
    /// at most one waits.
    held: Mutex<VecDeque<(ReceivedFrame, Instant)>>,
    ready: Condvar,
    /// A frame's own path, from its due time (arrival + hold) to its flip, smoothed (µs);
    /// [`NO_DELAY`] until one is measured. The hold is not in it: the picture's whole delay is
    /// this + `hold_us`.
    pub video_delay_us: AtomicI64,
    /// How long a frame waits for the sound before it may be shown (µs, 0..=MAX_PICTURE_HOLD).
    pub hold_us: AtomicI64,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            held: Mutex::default(),
            ready: Condvar::default(),
            video_delay_us: AtomicI64::new(NO_DELAY),
            hold_us: AtomicI64::new(0),
        }
    }
}

impl Shared {
    fn hold(&self) -> Duration {
        Duration::from_micros(self.hold_us.load(Ordering::Relaxed).max(0) as u64)
    }

    /// Drop every held frame a newer due one replaces at `now`, and the oldest past
    /// [`MAX_HELD_FRAMES`]. Returns how many went.
    fn prune(held: &mut VecDeque<(ReceivedFrame, Instant)>, hold: Duration, now: Instant) -> u64 {
        let mut gone = 0;
        while held.len() > MAX_HELD_FRAMES || (held.len() > 1 && held[1].1 + hold <= now) {
            held.pop_front();
            gone += 1;
        }
        gone
    }

    /// Offer a new frame that arrived `at`; frames it replaces count as dropped.
    pub fn offer(&self, frame: ReceivedFrame, at: Instant, counters: &Counters) {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.push_back((frame, at));
        let gone = Self::prune(&mut held, self.hold(), at);
        drop(held);
        self.ready.notify_one();
        Counters::add(&counters.video_dropped, gone);
    }

    /// Take the newest due frame and its due time (arrival + hold), waiting up to `timeout` for
    /// one; older due frames count as dropped.
    pub fn take(&self, timeout: Duration, counters: &Counters) -> Option<(ReceivedFrame, Instant)> {
        let deadline = Instant::now() + timeout;
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            let hold = self.hold();
            Counters::add(&counters.video_dropped, Self::prune(&mut held, hold, now));
            let wake = match held.front() {
                Some((_, at)) if *at + hold <= now => {
                    let (frame, at) = held.pop_front().expect("front checked");
                    return Some((frame, at + hold));
                }
                Some((_, at)) => (*at + hold).min(deadline),
                None => deadline,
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

    /// Hold the picture `hold` (clamped to [`MAX_PICTURE_HOLD`]); `true` when it changed.
    pub fn set_hold(&self, hold: Duration) -> bool {
        let us = hold.min(MAX_PICTURE_HOLD).as_micros() as i64;
        let old = self.hold_us.swap(us, Ordering::Relaxed);
        if old != us {
            // a shorter hold may make a waiting frame due now
            self.ready.notify_one();
        }
        old != us
    }

    /// The output is gone (closed or failing): the delay is unknown until a frame is shown again.
    pub fn picture_lost(&self, counters: &Counters) {
        self.video_delay_us.store(NO_DELAY, Ordering::Relaxed);
        counters.picture_delay_us.store(0, Ordering::Relaxed);
    }

    /// A frame due `due` (arrival + hold) is on screen at `now`: count it, fold in its path's
    /// delay.
    pub fn presented(&self, due: Instant, now: Instant, counters: &Counters) {
        Counters::add(&counters.video_presented, 1);
        self.note_delay(now.saturating_duration_since(due));
        counters.picture_delay_us.store(
            self.video_delay_us.load(Ordering::Relaxed) + self.hold_us.load(Ordering::Relaxed),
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

fn connect(configured: Option<&str>) -> anyhow::Result<NdiReceiver> {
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
    NdiReceiver::connect_with(secs, &label, |found, elapsed| {
        pick_source(configured, found, ip, elapsed)
    })
}

/// The input thread: connect, capture, hand out; reconnect on a source change or silence.
pub fn run_input(
    mut config: watch::Receiver<Config>,
    shared: Arc<Shared>,
    queue: Arc<Queue>,
    counters: Arc<Counters>,
    running: Arc<AtomicBool>,
) {
    let mut warned: Option<String> = None;
    while running.load(Ordering::Relaxed) {
        let cfg = config.borrow_and_update().clone();
        let source = cfg.video.ndi_source.clone();
        let mut rx = match connect(source.as_deref()) {
            Ok(rx) => rx,
            Err(e) => {
                let msg = format!("{e:#}");
                if warned.as_deref() != Some(msg.as_str()) {
                    tracing::warn!("input: {msg}; retrying");
                    warned = Some(msg);
                }
                std::thread::sleep(RETRY);
                continue;
            }
        };
        warned = None;
        tracing::info!("input: connected to {}", rx.source_name());
        counters.set_source(Some(rx.source_name().to_string()));
        let connected = Instant::now();
        let mut audio_path = AudioPath::new(cfg.audio.clone(), Instant::now());
        // Only a change of the sound's own settings rebuilds its processor (a picture-only PUT
        // must not reset the limiter mid-reduction).
        let mut current = cfg.clone();
        let mut last_frame = Instant::now();
        while running.load(Ordering::Relaxed) {
            if config.has_changed().unwrap_or(true) {
                let now = config.borrow_and_update().clone();
                if cfg.reconnects(&now) {
                    tracing::info!("input: source changed, reconnecting");
                    break;
                }
                if current.reconfigures_sound(&now) {
                    audio_path.set_config(now.audio.clone());
                }
                current = now;
            }
            if silent(last_frame, Instant::now()) {
                tracing::warn!(
                    "input: {} silent for {SOURCE_SILENT:?}, reconnecting",
                    rx.source_name()
                );
                break;
            }
            let got = match rx.capture(40) {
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
            match got {
                Some(Received::Video(frame)) => {
                    last_frame = Instant::now();
                    Counters::add(&counters.video_received, 1);
                    shared.offer(frame, last_frame, &counters);
                }
                Some(Received::Audio(a)) => {
                    last_frame = Instant::now();
                    audio_path.on_audio(a, last_frame, &queue, &counters, &shared);
                }
                None => {}
            }
        }
        counters.set_source(None);
        // Nothing is measured without a source: the status shows no stale offset or reduction,
        // and the picture of the next source waits for nothing until its sound is measured.
        set_hold(&shared, &counters, Duration::ZERO);
        counters.sound_delay_us.store(0, Ordering::Relaxed);
        counters.av_offset_us.store(0, Ordering::Relaxed);
        counters.limiter_reduction_mdb.store(0, Ordering::Relaxed);
    }
}

/// The video thread: open the configured output, present each newest frame, reopen on an output
/// change or a failure.
pub fn run_video(
    config: watch::Receiver<Config>,
    shared: Arc<Shared>,
    counters: Arc<Counters>,
    running: Arc<AtomicBool>,
) {
    let mut warned: Option<String> = None;
    let mut console = crate::console::Console::default();
    while running.load(Ordering::Relaxed) {
        // Before every open (the start, a reopen, each retry): the console never shows while
        // no picture is out, also after this process is gone.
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
        let want: Config = config.borrow().clone();
        let mut out = match KmsOutput::open(&want.output) {
            Ok(o) => o,
            Err(e) => {
                shared.picture_lost(&counters);
                let msg = format!("{e:#}");
                if warned.as_deref() != Some(msg.as_str()) {
                    tracing::warn!("video: {msg}; retrying every {RETRY:?}");
                    warned = Some(msg);
                }
                std::thread::sleep(RETRY);
                continue;
            }
        };
        warned = None;
        let mut warned_fourcc: Option<u32> = None;
        while running.load(Ordering::Relaxed) && !want.reconfigures_picture(&config.borrow()) {
            let Some((frame, due)) = shared.take(Duration::from_millis(200), &counters) else {
                continue;
            };
            if !drawable(frame.fourcc) {
                // The receiver asks for BGRX/BGRA; anything else cannot be drawn as it is.
                Counters::add(&counters.video_unreadable, 1);
                if warned_fourcc != Some(frame.fourcc) {
                    tracing::warn!(
                        "video: frames in FourCC {:#010x} cannot be drawn (BGRX/BGRA only)",
                        frame.fourcc
                    );
                    warned_fourcc = Some(frame.fourcc);
                }
                continue;
            }
            let pic = Picture {
                data: &frame.data,
                width: frame.width as usize,
                height: frame.height as usize,
                stride: frame.stride as usize,
            };
            match out.present(pic) {
                Ok(true) => shared.presented(due, Instant::now(), &counters),
                Ok(false) => Counters::add(&counters.video_unreadable, 1),
                Err(e) => {
                    Counters::add(&counters.video_dropped, 1);
                    tracing::warn!("video: {}: {e:#}; reopening in {RETRY:?}", out.label);
                    std::thread::sleep(RETRY);
                    break;
                }
            }
        }
        // Reopened (a failure, a picture change) or stopping: the old output's delay no longer
        // holds until a frame is shown on the new one.
        shared.picture_lost(&counters);
    }
}

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod tests;
