//! The threads between the NDI source and the outputs (vstack#51). One NDI connection carries
//! picture and sound, so both come from the same source by construction. The input thread hands
//! the newest picture to the video thread (a frame not yet shown is replaced, never queued behind)
//! and the sound to the audio queue, moved to play with the picture. The video thread presents
//! on vblank and measures each frame's arrival-to-screen delay, which the sound is aligned to.

use crate::audio::{self, Queue};
use crate::config::{AudioSettings, AudioSource, Config};
use crate::counters::Counters;
use crate::kms::{drawable, KmsOutput, Picture};
use crate::limiter::Processor;
use av_ndi::ndi::{NdiReceiver, Received, ReceivedAudio, ReceivedFrame};
use av_ndi::preview_source::{
    pick_preview_source, resolve_followed_preview_source, DiscoveredSource, DEFAULT_PREVIEW_SOURCE,
    STRIH_DNS_NAME,
};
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

    /// Take one NDI audio frame: nothing unless the sound's source is NDI. `video_delay_us` is
    /// the picture's measured delay, or [`NO_DELAY`].
    pub fn on_audio(
        &mut self,
        mut a: ReceivedAudio,
        now: Instant,
        queue: &Queue,
        counters: &Counters,
        video_delay_us: i64,
    ) {
        if self.cfg.source != AudioSource::Ndi {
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
        if video_delay_us == NO_DELAY || queue.channels.load(Ordering::Relaxed) == 0 {
            // No picture on screen, or no device playing: nothing to align, the sound (if any)
            // plays as it comes, and the offset reads 0 (nothing to compare).
            counters.av_offset_us.store(0, Ordering::Relaxed);
            self.streak = None;
            return;
        }
        let a = audio::align(audio::audio_delay_us(queue), video_delay_us);
        let late = matches!(a, audio::Align::Drop(_));
        self.streak = match (a, self.streak) {
            (audio::Align::Keep, _) => None,
            (_, Some((side, n))) if side == late => Some((side, n + 1)),
            _ => Some((late, 1)),
        };
        if matches!(self.streak, Some((_, n)) if n >= ALIGN_CONFIRM) {
            // Counted only when something moved: a late sound with nothing queued (the device's
            // own buffer is the delay) cannot be pulled earlier, and av_offset_ms shows that.
            if queue.apply(a) {
                Counters::add(&counters.av_corrections, 1);
            }
            self.streak = None;
        }
        counters.av_offset_us.store(
            audio::audio_delay_us(queue) - video_delay_us,
            Ordering::Relaxed,
        );
    }
}

/// `Shared::video_delay_us` before a frame reached the screen (or after the output was lost): no
/// delay measured, so the sound is never moved to it.
pub const NO_DELAY: i64 = i64::MIN;

/// The picture waiting for the screen, and the measured video delay.
pub struct Shared {
    latest: Mutex<Option<(ReceivedFrame, Instant)>>,
    ready: Condvar,
    /// A frame's arrival to its flip, smoothed (µs); [`NO_DELAY`] until one is measured.
    pub video_delay_us: AtomicI64,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            latest: Mutex::default(),
            ready: Condvar::default(),
            video_delay_us: AtomicI64::new(NO_DELAY),
        }
    }
}

impl Shared {
    /// Offer a new frame; `true` when it replaced one never shown.
    pub fn offer(&self, frame: ReceivedFrame, at: Instant) -> bool {
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        let old = latest.replace((frame, at));
        drop(latest);
        self.ready.notify_one();
        // the replaced frame is freed outside the lock
        old.is_some()
    }

    /// Take the waiting frame, waiting up to `timeout` for one.
    pub fn take(&self, timeout: Duration) -> Option<(ReceivedFrame, Instant)> {
        let guard = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        let (mut guard, _) = self
            .ready
            .wait_timeout_while(guard, timeout, |f| f.is_none())
            .unwrap_or_else(|e| e.into_inner());
        guard.take()
    }

    /// The output is gone (closed or failing): the delay is unknown until a frame is shown again.
    pub fn picture_lost(&self) {
        self.video_delay_us.store(NO_DELAY, Ordering::Relaxed);
    }

    /// A frame that arrived `at` is on screen at `now`: count it, fold in its delay.
    pub fn presented(&self, at: Instant, now: Instant, counters: &Counters) {
        Counters::add(&counters.video_presented, 1);
        self.note_delay(now.saturating_duration_since(at));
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
        counters.ndi_connected.store(true, Ordering::Relaxed);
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
                    if shared.offer(frame, last_frame) {
                        Counters::add(&counters.video_dropped, 1);
                    }
                }
                Some(Received::Audio(a)) => {
                    last_frame = Instant::now();
                    let video = shared.video_delay_us.load(Ordering::Relaxed);
                    audio_path.on_audio(a, last_frame, &queue, &counters, video);
                }
                None => {}
            }
        }
        counters.ndi_connected.store(false, Ordering::Relaxed);
        // Nothing is measured without a source: the status shows no stale offset or reduction.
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
    while running.load(Ordering::Relaxed) {
        let want: Config = config.borrow().clone();
        let mut out = match KmsOutput::open(&want.output) {
            Ok(o) => o,
            Err(e) => {
                shared.picture_lost();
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
            let Some((frame, at)) = shared.take(Duration::from_millis(200)) else {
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
                Ok(true) => shared.presented(at, Instant::now(), &counters),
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
        shared.picture_lost();
    }
}

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod tests;
