//! Issue 1387 -- the cambox JPEG XS sender (slice 1: one configured receiver, no OBS side yet;
//! slice 1b: two frames in flight, the hand-off before the NDI send, AVX2 conversion).
//!
//! OFF by default: without a target (`CAMERA_BOX_JXS_TARGET`, or the camera's saved config,
//! vstack#126) [`JxsSender::start_camera_link`] returns `None`, no thread, socket or encoder exists,
//! and the capture loop's NDI path does not change.
//!
//! When set, the capture thread hands each emitted frame over through [`JxsHandoff::offer`] right
//! after its genlock timecode is fixed and BEFORE the NDI send: it converts the YUYV frame
//! straight into one of the link's reusable planar pictures ([`FRAMES_IN_FLIGHT`], more on a link
//! whose receiver holds a reserve, vstack#117; AVX2, no separate copy) and
//! queues it, never waiting. With every picture in use the frame is dropped and counted
//! (`dropped_busy`). The timecode is the SAME value the NDI frame carries.
//!
//! Three threads, pinned to the encoder's explicit core set (the off-capture cores of the #1198
//! split, or [`CORES_ENV`] inside them; the capture core and its IRQ core are never used):
//! - `jxs-feed` opens the SVT-JPEG-XS encoder (latency profile, decomp_v 2, 4 bpp: issue comment
//!   6489868243; one slice-pack thread per core, its threads inherit the core set) and submits
//!   each converted picture at once, so frame N+1 is encoding while frame N's last slices go out;
//! - `jxs-open` opens the encoder of every later bpp step and closes the one before it, so no
//!   frame waits on either (vstack#97: an open took 50-120 ms on a loaded camera);
//! - `jxs-send` reads each frame's packets the moment the encoder produces them and sends every
//!   slice as one `send` with `UDP_SEGMENT` (UDP GSO; wire format: `crate::jxs_link`), then gives
//!   the picture back. With a pace rate (`SenderOptions::pace_mbps`, [`PACE_ENV`] on a cambox,
//!   default 0 = line rate) it holds each send until its departure on the pace schedule
//!   (`crate::jxs_link::pace`): the waiting happens on this thread only. A paced frame's sends
//!   are queued ([`PacedQueue`]) while the encoder is polled for its packets, the due ones going
//!   out between them, so its picture goes back when the frame is CODED and the rest leaves on
//!   the schedule after (vstack#27: holding the picture over the frame-spread's ~27 ms of wire
//!   cost the next frame on strih-snv).
//!
//! Every 5 s it logs the `jxs send: fps= ...` status line (its fields:
//! `jxs_link::SendWindow::status_line`). A frame in flight with no packet for [`WEDGE_MS`] logs one
//! `CRITICAL jxs send: encoder wedged` line from the feeder (the status line lives on the packet
//! thread, which is the one stuck).
//!
//! The codec needs the `jxs` cargo feature (CI's deployed `camera-box-linux-amd64` carries it).
//! A build without it logs one ERROR when the target is set and stays off.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::jxs_link;

/// The environment variable that turns the link on.
pub const TARGET_ENV: &str = "CAMERA_BOX_JXS_TARGET";
/// Status line period.
pub const STATUS_PERIOD: std::time::Duration = std::time::Duration::from_secs(5);
/// Socket send buffer: a whole 1080p frame at 4 bpp (~1.04 MB) plus headers, twice.
pub const SEND_BUFFER_BYTES: i32 = 4 * 1024 * 1024;

/// The `SO_MARK` the JPEG XS socket carries: the cambox egress pacing (issue 1242) paces every
/// flow at 400 Mb/s in an `fq`, and its `fw` filter on this mark sends the JPEG XS flow past that
/// fq at line rate (issue 1387). The ONE declaration is `CAMBOX_EGRESS_PACING_JXS_MARK` in
/// `scripts/lib/cambox-egress-pacing.sh`; a pytest pins this value equal to it.
pub const JXS_SOCKET_MARK: u32 = 0x1387;

/// The `IP_TOS` byte of every JPEG XS datagram (and of the receiver reports): DSCP AF41 (34, the
/// byte 34 x 4 = 0x88, ECN bits 0), the interactive-video class of RFC 4594 and RFC 8837 (WebRTC
/// video). Not EF (46): that is the voice class, and a switch serving EF from a strict-priority
/// queue would starve every other flow under a 500 Mb/s video stream. A marking only: a switch
/// that trusts DSCP queues the link apart from bulk traffic, one that does not ignores it
/// (issue 1387; beside `SO_MARK` [`JXS_SOCKET_MARK`], which never leaves the host).
pub const JXS_IP_TOS: libc::c_int = 0x88;
/// The DSCP code point inside [`JXS_IP_TOS`] (its upper six bits).
pub const JXS_DSCP: u8 = 34;
const _: () = assert!(JXS_IP_TOS == JXS_DSCP as libc::c_int * 4);

/// `UDP_SEGMENT` / `UDP_GRO` (linux/udp.h; spelled here so an older `libc` cannot lack them).
pub const UDP_SEGMENT: libc::c_int = 103;
pub const UDP_GRO: libc::c_int = 104;

/// Frames the sender holds at once: one whose slices are coming out, one the encoder already
/// started, and one spare. A frame that finds every picture busy is `dropped_busy`. A paced frame
/// gives its picture back once coded, before the rest of its slices leave on the schedule
/// (vstack#27). The spare absorbs one encode of up to three frame intervals (100 ms at 30 fps):
/// with two, an 84 ms encode while OBS started dropped frames on strih-snv (vstack#30). In the
/// steady state an encode (~28 ms) is shorter than a frame interval, so the spare stays unused.
/// A link whose receiver holds a resend reserve holds more ([`MAX_FRAMES_IN_FLIGHT`], vstack#117).
pub const FRAMES_IN_FLIGHT: usize = 3;
/// vstack#117: the most pictures a link holds. A link whose receiver holds a resend reserve gets as
/// many pictures as whole frame intervals fit in that reserve, at least [`FRAMES_IN_FLIGHT`] and at
/// most this: 8 absorb a host stall of ~266 ms at 30 fps, twice the ~100-140 ms OBS stalls on
/// strih-snv (21.12.2026).
pub const MAX_FRAMES_IN_FLIGHT: usize = 8;
// the feeder's job queue (`FRAMES_IN_FLIGHT * 4`) takes the deepest pool's frames and a session
// change: a full queue only makes the feeder wait, but it must never wait in the steady state
const _: () = assert!(FRAMES_IN_FLIGHT * 4 >= MAX_FRAMES_IN_FLIGHT + 2);
/// The environment variable that names the encoder's cores explicitly (a cpulist, `0-1`); it must
/// lie inside the off-capture cores (issue 1198 split), else it is ignored with a WARN.
pub const CORES_ENV: &str = "CAMERA_BOX_JXS_CORES";
/// The most slice-pack threads the encoder runs (a 1080p frame has 68 slices).
pub const MAX_SLICE_THREADS: usize = 4;
/// The encoder's core set: [`CORES_ENV`] when it is set and inside `allowed` (the off-capture
/// cores), else `allowed`. `Err` names why an override was refused (the caller logs it and uses
/// `allowed`).
pub fn select_encoder_cores(
    override_list: Option<&str>,
    allowed: &[usize],
) -> Result<Vec<usize>, String> {
    let Some(raw) = override_list.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(allowed.to_vec());
    };
    let cores = crate::affinity::parse_cpulist(raw);
    if cores.is_empty() {
        return Err(format!("{CORES_ENV}='{raw}' is not a cpulist"));
    }
    if let Some(c) = cores.iter().find(|c| !allowed.contains(c)) {
        return Err(format!(
            "{CORES_ENV}='{raw}' names core {c}, outside the off-capture cores {allowed:?} (the capture core and its IRQ core stay untouched)"
        ));
    }
    Ok(cores)
}

/// The slice-pack threads for a core set: one per core, at least 1, at most
/// [`MAX_SLICE_THREADS`].
pub fn slice_threads_for(cores: &[usize]) -> u32 {
    cores.len().clamp(1, MAX_SLICE_THREADS) as u32
}

/// No packet for this long while a frame is in flight = the encoder is wedged (~60 frames at
/// 30 fps; one frame's budget is 33.3 ms). Alert-only: the link cannot recover a hung library
/// call, the capture loop and NDI are never touched.
pub const WEDGE_MS: u64 = 2_000;
// far above one frame's 33.3 ms budget: a slow frame is never an alarm
const _: () = assert!(WEDGE_MS > 30 * 34);
/// How often the feeder looks at the packet thread's progress.
pub const WEDGE_CHECK_PERIOD: std::time::Duration = std::time::Duration::from_millis(500);

/// Whether the encoder is wedged: a frame in flight and no packet progress for [`WEDGE_MS`].
pub fn encoder_wedged(in_flight: usize, ms_since_progress: u64) -> bool {
    in_flight > 0 && ms_since_progress >= WEDGE_MS
}

/// Milliseconds since the first call in this process (the progress clock).
#[cfg_attr(not(feature = "jxs"), allow(dead_code))]
fn monotonic_ms() -> u64 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// The pictures a link holds (vstack#117): [`FRAMES_IN_FLIGHT`] unless the link was made with
/// more.
#[derive(Debug)]
#[cfg_attr(not(feature = "jxs"), allow(dead_code))]
struct Pool(usize);

impl Default for Pool {
    fn default() -> Self {
        Self(FRAMES_IN_FLIGHT)
    }
}

/// Counters the capture thread and the two sender threads share (read and reset by the status
/// line).
#[derive(Debug, Default)]
#[cfg_attr(not(feature = "jxs"), allow(dead_code))]
struct Stats {
    /// The link's pictures (the status window's `in_flight` cap).
    pool: Pool,
    dropped_busy: AtomicU64,
    not_yuyv: AtomicBool,
    convert_errors: AtomicU64,
    convert_count: AtomicU64,
    convert_ns_sum: AtomicU64,
    convert_ns_max: AtomicU64,
    /// Frames submitted to the encoder and not yet received back (their last packet read).
    in_flight: AtomicUsize,
    in_flight_max: AtomicUsize,
    /// [`monotonic_ms`] of the packet thread's last sign of life (a loop turn or a packet).
    progress_ms: AtomicU64,
    /// Frames dropped busy since the automatic bpp's last one-second tick (issue 1387).
    dropped_tick: AtomicU64,
    /// The hand-off ages of this status window: `[timecode -> hand-off, capture instant ->
    /// hand-off]`. The capture thread only `try_lock`s it (a sample is skipped rather than ever
    /// waiting); the status line holds it for a copy.
    handoff_age: std::sync::Mutex<[jxs_link::HandoffAge; 2]>,
    /// The stamp of the last frame the hand-off TOOK (0 = none yet): the capture thread's only
    /// state for [`jxs_link::jxs_fill_slot`] (issue 1387).
    last_taken_100ns: AtomicI64,
    /// Frames sent on a 30 fps slot the capture skipped, since the last status line.
    slot_fills: AtomicU64,
    /// [`JxsFrame::signal`] of the newest frame offered, as `sender_state::signal_code` (vstack#185).
    signal: AtomicU8,
}

#[cfg_attr(not(feature = "jxs"), allow(dead_code))]
impl Stats {
    /// A frame dropped because every picture was busy (the status line and the auto bpp).
    fn note_dropped(&self) {
        self.dropped_busy.fetch_add(1, Ordering::Relaxed);
        self.dropped_tick.fetch_add(1, Ordering::Relaxed);
    }

    /// The frame stamped `timecode_100ns`, captured at `capture_100ns` (0 = unknown), is handed
    /// over at wall clock `now_100ns` (the capture thread; never blocks, never allocates).
    fn note_handoff(&self, timecode_100ns: i64, capture_100ns: i64, now_100ns: i64) {
        if let Ok(mut a) = self.handoff_age.try_lock() {
            a[0].note(jxs_link::handoff_age_100ns(timecode_100ns, now_100ns));
            if capture_100ns > 0 {
                a[1].note(jxs_link::handoff_age_100ns(capture_100ns, now_100ns));
            }
        }
    }

    fn note_convert(&self, ns: u64) {
        self.convert_count.fetch_add(1, Ordering::Relaxed);
        self.convert_ns_sum.fetch_add(ns, Ordering::Relaxed);
        self.convert_ns_max.fetch_max(ns, Ordering::Relaxed);
    }

    /// Move the shared counters into `w` and reset them (the in-flight max restarts from now).
    fn drain_into(&self, w: &mut jxs_link::SendWindow) {
        w.dropped_busy = self.dropped_busy.swap(0, Ordering::Relaxed);
        w.slot_fills = self.slot_fills.swap(0, Ordering::Relaxed);
        w.encode_errors += self.convert_errors.swap(0, Ordering::Relaxed);
        w.convert_count = self.convert_count.swap(0, Ordering::Relaxed);
        w.convert_ms_sum = self.convert_ns_sum.swap(0, Ordering::Relaxed) as f64 / 1e6;
        w.convert_ms_max = self.convert_ns_max.swap(0, Ordering::Relaxed) as f64 / 1e6;
        let now = self.in_flight.load(Ordering::Relaxed);
        w.in_flight_max = self.in_flight_max.swap(now, Ordering::Relaxed) as u64;
        w.in_flight_cap = self.pool.0 as u64;
        if let Ok(mut a) = self.handoff_age.lock() {
            let [stamp, capture] = std::mem::take(&mut *a);
            w.handoff_age = stamp;
            w.capture_age = capture;
        }
    }
}

#[cfg(feature = "jxs")]
pub use handoff::JxsHandoff;

/// The capture thread's handle without the codec: never constructed (the link stays off).
#[cfg(not(feature = "jxs"))]
pub struct JxsHandoff {
    never: std::convert::Infallible,
}

#[cfg(not(feature = "jxs"))]
impl JxsHandoff {
    pub fn offer(&self, _frame: &JxsFrame<'_>) {
        match self.never {}
    }

    pub fn dropped_busy(&self) -> u64 {
        match self.never {}
    }

    pub fn offer_raw(&self, _frame: &RawFrame<'_>) -> Offered {
        match self.never {}
    }

    pub fn take_window(&self) -> Option<(u64, jxs_link::SendWindow)> {
        match self.never {}
    }

    pub fn close(self) -> Vec<std::thread::JoinHandle<()>> {
        match self.never {}
    }
}

/// The cambox link as the capture loop holds it ([`JxsSender::start_camera_link`]): the hand-off
/// once the link socket connected. A socket that cannot connect yet (no route while the network
/// comes up after a power cycle or a move) is retried on its own thread, never given up (issue
/// 1387, 1.11.2026: every SNV camera came back black on JPEG XS after a reboot while NDI
/// recovered). Until then every frame is skipped; NDI and the capture never wait for it.
pub struct JxsLink {
    ready: std::cell::OnceCell<JxsHandoff>,
    pending: Option<std::sync::mpsc::Receiver<JxsHandoff>>,
    /// The `jxs-connect` thread of a link that had to retry.
    connector: Option<std::thread::JoinHandle<()>>,
    /// Held while the link is: the `jxs-connect` thread stops retrying once it is gone.
    _alive: std::sync::Arc<()>,
}

impl JxsLink {
    #[cfg_attr(not(feature = "jxs"), allow(dead_code))]
    fn ready(h: JxsHandoff) -> Self {
        let ready = std::cell::OnceCell::new();
        let _ = ready.set(h);
        Self {
            ready,
            pending: None,
            connector: None,
            _alive: Default::default(),
        }
    }

    #[cfg_attr(not(feature = "jxs"), allow(dead_code))]
    fn pending(
        rx: std::sync::mpsc::Receiver<JxsHandoff>,
        connector: std::thread::JoinHandle<()>,
        alive: std::sync::Arc<()>,
    ) -> Self {
        Self {
            ready: std::cell::OnceCell::new(),
            pending: Some(rx),
            connector: Some(connector),
            _alive: alive,
        }
    }

    /// The hand-off once the link is up; `None` while its socket still retries (one channel
    /// read, never a wait).
    pub fn handoff(&self) -> Option<&JxsHandoff> {
        if let Some(h) = self.ready.get() {
            return Some(h);
        }
        let h = self.pending.as_ref()?.try_recv().ok()?;
        Some(self.ready.get_or_init(|| h))
    }

    /// [`JxsHandoff::offer`] once the link is up; before that the frame is skipped.
    pub fn offer(&self, frame: &JxsFrame<'_>) {
        if let Some(h) = self.handoff() {
            h.offer(frame);
        }
    }

    /// Close the link and hand over its threads that still run (vstack#134): one the encoder
    /// library holds past [`JxsHandoff::close`]'s bound, a `jxs-connect` in a name lookup. The
    /// link is all gone once they have ended.
    pub fn close(self) -> Vec<std::thread::JoinHandle<()>> {
        let Self {
            ready,
            pending,
            connector,
            _alive,
        } = self;
        drop(_alive);
        // a hand-off `jxs-connect` still has on offer comes back to it, and it closes that one
        drop(pending);
        let mut left = ready.into_inner().map_or_else(Vec::new, JxsHandoff::close);
        if let Some(connector) = connector {
            connector.thread().unpark(); // out of its wait for the next try
            left.push(connector);
        }
        left
    }
}

/// How often a link socket that cannot connect yet is tried again.
pub const CONNECT_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

/// Whether a failed link-socket connect is worth another try: everything but a target the link
/// can never use (an IPv6 address, `Unsupported`). No route, no address yet (the network or the
/// resolver still coming up) and every other socket error retry.
pub fn connect_error_retries(e: &std::io::Error) -> bool {
    e.kind() != std::io::ErrorKind::Unsupported
}

/// Every how many tries the `jxs-connect` thread repeats that it is still retrying (10 min at
/// [`CONNECT_RETRY`]), so a long outage stays visible after the first WARN.
pub const RETRY_REMINDER_TRIES: u64 = 600;

/// How many different connect errors the `jxs-connect` thread names; past them only the
/// reminder speaks, so errors that alternate never log every second.
const RETRY_LOG_KINDS: usize = 8;

/// What the `jxs-connect` thread logs while its target cannot connect: each error text once
/// (at most [`RETRY_LOG_KINDS`] of them) and a reminder every [`RETRY_REMINDER_TRIES`] tries.
#[derive(Debug, Default)]
pub struct RetryLog {
    seen: Vec<String>,
}

impl RetryLog {
    /// The log with the start's error already named (its WARN went out with the start).
    pub fn seeded(first: &str) -> Self {
        Self {
            seen: vec![first.to_string()],
        }
    }

    /// The line to log for try `tries` that failed with `error`, or `None`.
    pub fn note(&mut self, tries: u64, error: &str) -> Option<String> {
        if !self.seen.iter().any(|e| e == error) && self.seen.len() < RETRY_LOG_KINDS {
            self.seen.push(error.to_string());
            return Some(format!("{error} -- still retrying ({tries} tries)"));
        }
        tries
            .is_multiple_of(RETRY_REMINDER_TRIES)
            .then(|| format!("{error} -- still retrying ({tries} tries, no connect yet)"))
    }
}

/// One emitted frame as the capture loop hands it over.
#[derive(Debug, Clone, Copy)]
pub struct JxsFrame<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub yuyv: bool,
    /// The genlock timecode the NDI frame carries (the emit-grid boundary AT OR BEFORE the
    /// capture instant).
    pub timecode_100ns: i64,
    /// The frame's RAW capture instant (its V4L2 stamp mapped to the same wall clock, never the
    /// phase tracker's slot middle; 0 = unknown): with the timecode it splits `handoff_age_ms`
    /// into where the capture sits against its stamped slot and the capture -> hand-off time.
    pub capture_realtime_100ns: i64,
    /// The NDI emit rate (0 = genlock off): selects the [`jxs_link::JXS_FPS`] frames.
    pub emit_fps: u32,
    /// Whether the camera gives a picture, or this one is the card's own in its place (vstack#185;
    /// `None` = not known). The receiver hears it (`jxs_link::SenderSays`).
    pub signal: Option<bool>,
}

/// What a camera's environment sets for its link ([`JxsSender::env_settings`]): the values it
/// starts with (`target`, `resend_hold_ms`, the options' bpp ceiling) until its config sets others
/// (vstack#126), and the ones only the environment has.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvSettings {
    /// [`TARGET_ENV`]: `Ok(None)` = off, `Err` = refused.
    pub target: Result<Option<String>, String>,
    /// The options without the resends; `Err` = a refused datagram size, no link runs with it.
    pub options: Result<SenderOptions, String>,
    pub resend_hold_ms: u32,
    pub resend_cap: u32,
}

impl EnvSettings {
    /// The settings `env` names, a refused value logged (its default is named in the line).
    /// `encoder` are the cores the link's threads may run on ([`CORES_ENV`] can only narrow them),
    /// `workers` those of the kernel's unbound workers (`None` = unknown): the two decide the
    /// encoder's own priority ([`camera_fifo`]).
    pub fn from_box(
        env: impl Fn(&str) -> Option<String>,
        encoder: &[usize],
        workers: Option<&[usize]>,
    ) -> EnvSettings {
        let (bpp, warnings) = parse_bpp_mode(
            env(BPP_ENV).as_deref(),
            env(BPP_MIN_ENV).as_deref(),
            env(BPP_MAX_ENV).as_deref(),
        );
        for w in warnings {
            tracing::warn!("jxs send: {w} (issue 1387)");
        }
        let fifo = camera_fifo(env(FIFO_ENV).as_deref(), encoder, workers).unwrap_or_else(|e| {
            tracing::warn!("jxs send: {e} -- the encoder stays SCHED_OTHER (issue 1387)");
            None
        });
        let pace = parse_pace_mbps(env(PACE_ENV).as_deref()).unwrap_or_else(|e| {
            tracing::warn!("jxs send: {e} -- sending at line rate (issue 1387)");
            0
        });
        let (resend_hold_ms, resend_cap, warnings) = parse_resend(
            env(RESEND_HOLD_ENV).as_deref(),
            env(RESEND_CAP_ENV).as_deref(),
        );
        for w in warnings {
            tracing::warn!("jxs send: {w} (vstack#64)");
        }
        EnvSettings {
            target: jxs_link::parse_target(env(TARGET_ENV).as_deref()),
            options: jxs_link::parse_datagram_size(env(jxs_link::DATAGRAM_ENV).as_deref()).map(
                |datagram| {
                    SenderOptions::new(bpp, fifo)
                        .with_pace(pace)
                        .with_datagram(datagram)
                },
            ),
            resend_hold_ms,
            resend_cap,
        }
    }

    /// The options of a link with the config's `bpp_max` and `resend_hold_ms` for frames of size
    /// `picture`. `Err`: a refused datagram size, which the receiver may not run, so every frame
    /// would be lost; the link stays off rather than guess one (vstack#58).
    pub fn options_for(
        &self,
        bpp_max: u32,
        resend_hold_ms: u32,
        picture: (u32, u32),
    ) -> Result<SenderOptions, String> {
        let own = self.options.clone()?;
        Ok(SenderOptions {
            bpp: own.bpp.with_max(bpp_max),
            ..own
        }
        .with_resend(resend_hold_ms, self.resend_cap)
        .with_picture(picture.0, picture.1))
    }
}

/// Entry point for the capture loop.
pub struct JxsSender;

impl JxsSender {
    /// The box's own settings from the environment ([`EnvSettings::from_box`]).
    pub fn env_settings() -> EnvSettings {
        let (encoder, _, _) = crate::affinity::off_capture_split();
        EnvSettings::from_box(
            |k| std::env::var(k).ok(),
            &encoder,
            crate::affinity::unbound_worker_cores().as_deref(),
        )
    }

    /// Start the camera's link to `target` (`host:port`; `None` / blank = `None`, nothing
    /// created) with the box's own settings `env`, `bpp_max` as [`BppMode::with_max`] takes it, `picture` the
    /// size of its frames, resending for a receiver that holds `resend_hold_ms` (0 = off). A socket that cannot connect yet
    /// retries every [`CONNECT_RETRY`] ([`JxsLink`]), any other failure is logged and the link
    /// stays off (`None`), never the capture loop. `on` = [`Self::start_retrying`]'s.
    pub fn start_camera_link(
        target: Option<&str>,
        hostname: &str,
        env: &EnvSettings,
        bpp_max: u32,
        resend_hold_ms: u32,
        picture: (u32, u32),
        on: impl Fn() -> bool + Send + 'static,
    ) -> Option<JxsLink> {
        if jxs_link::parse_target(target) == Ok(None) {
            return None;
        }
        let opts = match env.options_for(bpp_max, resend_hold_ms, picture) {
            Ok(o) => o,
            Err(e) => {
                tracing::error!("{e} -- the JPEG XS link stays off (vstack#58)");
                return None;
            }
        };
        Self::start_retrying(
            target,
            hostname,
            opts,
            on,
            JxsSocket::connect,
            CONNECT_RETRY,
        )
    }

    /// The target passed in and the default bpp (tests).
    pub fn start(value: Option<&str>, hostname: &str) -> Option<JxsHandoff> {
        Self::start_with(value, hostname, None)
    }

    /// The target and [`BPP_ENV`] passed in (automatic bpp when it is `None`), SCHED_OTHER.
    pub fn start_with(
        value: Option<&str>,
        hostname: &str,
        bpp_value: Option<&str>,
    ) -> Option<JxsHandoff> {
        let (bpp, warnings) = parse_bpp_mode(bpp_value, None, None);
        for w in warnings {
            tracing::warn!("jxs send: {w} (issue 1387)");
        }
        Self::start_with_options(value, hostname, SenderOptions::new(bpp, None))
    }

    /// The target and the options passed in.
    pub fn start_with_options(
        value: Option<&str>,
        hostname: &str,
        opts: SenderOptions,
    ) -> Option<JxsHandoff> {
        let target = match jxs_link::parse_target(value) {
            Ok(None) => return None,
            Ok(Some(t)) => t,
            Err(e) => {
                tracing::error!("{e} -- the JPEG XS link stays off (issue 1387)");
                return None;
            }
        };
        start_worker(target, jxs_link::camera_id_from_hostname(hostname), opts)
    }

    /// The cambox entry: like [`Self::start_with_options`], but a socket that cannot connect yet
    /// is tried again every `retry` on its own thread ([`JxsLink`]); `connect` is
    /// [`JxsSocket::connect`] in production (a test injects a failing one). Once `on` is false
    /// (the camera was switched off, vstack#134) no link opens, also not when a name lookup ends
    /// only then.
    pub fn start_retrying<C>(
        value: Option<&str>,
        hostname: &str,
        opts: SenderOptions,
        on: impl Fn() -> bool + Send + 'static,
        connect: C,
        retry: std::time::Duration,
    ) -> Option<JxsLink>
    where
        C: FnMut(&str) -> std::io::Result<JxsSocket> + Send + 'static,
    {
        let target = match jxs_link::parse_target(value) {
            Ok(None) => return None,
            Ok(Some(t)) => t,
            Err(e) => {
                tracing::error!("{e} -- the JPEG XS link stays off (issue 1387)");
                return None;
            }
        };
        start_link_worker(
            target,
            jxs_link::camera_id_from_hostname(hostname),
            opts,
            on,
            connect,
            retry,
        )
    }
}

#[cfg(not(feature = "jxs"))]
fn start_worker(target: String, _camera_id: u8, _opts: SenderOptions) -> Option<JxsHandoff> {
    tracing::error!(
        "{TARGET_ENV}={target} is set, but this camera-box was built without the `jxs` feature -- \
         the JPEG XS link stays off (issue 1387)"
    );
    None
}

#[cfg(not(feature = "jxs"))]
fn start_link_worker<C>(
    target: String,
    camera_id: u8,
    opts: SenderOptions,
    _on: impl Fn() -> bool + Send + 'static,
    _connect: C,
    _retry: std::time::Duration,
) -> Option<JxsLink> {
    start_worker(target, camera_id, opts).map(JxsLink::ready)
}

#[cfg(feature = "jxs")]
fn start_worker(target: String, camera_id: u8, opts: SenderOptions) -> Option<JxsHandoff> {
    let socket = match JxsSocket::connect(&target) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(
                "JPEG XS target {target}: {e} -- the JPEG XS link stays off (issue 1387)"
            );
            return None;
        }
    };
    start_with_socket(socket, &target, camera_id, opts)
}

#[cfg(feature = "jxs")]
fn start_link_worker<C>(
    target: String,
    camera_id: u8,
    opts: SenderOptions,
    on: impl Fn() -> bool + Send + 'static,
    mut connect: C,
    retry: std::time::Duration,
) -> Option<JxsLink>
where
    C: FnMut(&str) -> std::io::Result<JxsSocket> + Send + 'static,
{
    let first = connect(&target);
    if !on() {
        tracing::info!("jxs send: {target} is no longer wanted (vstack#134)");
        return None;
    }
    let first = match first {
        Ok(socket) => {
            return start_with_socket(socket, &target, camera_id, opts).map(JxsLink::ready)
        }
        Err(e) if !connect_error_retries(&e) => {
            tracing::error!(
                "JPEG XS target {target}: {e} -- the JPEG XS link stays off (issue 1387)"
            );
            return None;
        }
        Err(e) => e,
    };
    tracing::warn!(
        "JPEG XS target {target}: {first} -- the JPEG XS link retries every {} ms until it connects, NDI is not affected (issue 1387)",
        retry.as_millis()
    );
    let (tx, rx) = std::sync::mpsc::sync_channel(0);
    let alive = std::sync::Arc::new(());
    let link = std::sync::Arc::downgrade(&alive);
    let wanted = move || link.strong_count() > 0 && on();
    let shown = target.clone();
    let spawned = std::thread::Builder::new()
        .name("jxs-connect".to_string())
        .spawn(move || {
            // camera-box.service starts the process on the capture core: never wake there, and
            // let the encoder threads this thread spawns start off it too
            crate::affinity::pin_off_capture_core("jxs-connect");
            let mut log = RetryLog::seeded(&first.to_string());
            for tries in 2u64.. {
                std::thread::park_timeout(retry); // `JxsLink::close` ends it at once
                if !wanted() {
                    tracing::info!(
                        "jxs send: {target} is no longer wanted (vstack#126)"
                    );
                    return;
                }
                let tried = connect(&target);
                // a name lookup can outlast the link that wanted it
                if !wanted() {
                    return;
                }
                match tried {
                    Ok(socket) => {
                        tracing::info!(
                            "jxs send: {target} connected after {tries} tries (issue 1387)"
                        );
                        if let Some(h) = start_with_socket(socket, &target, camera_id, opts) {
                            // taken at the link's next frame; a link closed meanwhile gives the
                            // hand-off back, and this thread ends only once its threads have
                            if let Err(std::sync::mpsc::SendError(h)) = tx.send(h) {
                                for thread in h.close() {
                                    let _ = thread.join();
                                }
                            }
                        }
                        return;
                    }
                    Err(e) if !connect_error_retries(&e) => {
                        tracing::error!(
                            "JPEG XS target {target}: {e} -- the JPEG XS link stays off (issue 1387)"
                        );
                        return;
                    }
                    Err(e) => {
                        if let Some(line) = log.note(tries, &e.to_string()) {
                            tracing::warn!("JPEG XS target {target}: {line} (issue 1387)");
                        }
                    }
                }
            }
        });
    match spawned {
        Ok(connector) => Some(JxsLink::pending(rx, connector, alive)),
        Err(e) => {
            tracing::error!(
                "JPEG XS target {shown}: cannot start the retry thread: {e} -- the JPEG XS link stays off (issue 1387)"
            );
            None
        }
    }
}

/// The threads of a link whose socket connected.
#[cfg(feature = "jxs")]
fn start_with_socket(
    socket: JxsSocket,
    target: &str,
    camera_id: u8,
    opts: SenderOptions,
) -> Option<JxsHandoff> {
    let (allowed, capture, reserved) = crate::affinity::off_capture_split();
    let env_cores = std::env::var(CORES_ENV).ok();
    let cores = match select_encoder_cores(env_cores.as_deref(), &allowed) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("jxs send: {e} -- using {allowed:?} (issue 1387)");
            allowed.clone()
        }
    };
    if let Some(errno) = socket.mark_error {
        tracing::warn!(
            "jxs send: SO_MARK {JXS_SOCKET_MARK:#x} refused ({}; needs CAP_NET_ADMIN or CAP_NET_RAW) -- the cambox egress pacing paces this JPEG XS flow at 400 Mb/s with NDI instead of line rate (issue 1387)",
            std::io::Error::from_raw_os_error(errno)
        );
    }
    tracing::info!(
        "jxs send: link ON to {} (camera id {camera_id}, UDP GSO {}, datagram 1472{}, egress mark {}, send buffer {} bytes) -- JPEG XS {} at {} fps (the strih grid, NDI stays at its emit rate), latency profile, {} frames in flight, encoder on cores {cores:?} with {} slice threads ({}) (capture core {capture:?}, capture-IRQ core {reserved:?} untouched), send {}, beside NDI (issue 1387)",
        socket
            .peer()
            .map(|a| a.to_string())
            .unwrap_or_else(|_| target.to_string()),
        if socket.gso() { "on" } else { "OFF: one send per datagram" },
        if opts.datagram.is_jumbo() { " (8972 permitted once a probe passes)" } else { "" },
        socket.egress_text(),
        socket.send_buffer(),
        bpp_mode_text(opts.bpp),
        jxs_link::JXS_FPS,
        opts.frames_in_flight,
        slice_threads_for(&cores),
        opts.fifo
            .map(|p| format!(
                "SCHED_FIFO {p}, below the capture's {}",
                crate::affinity::CAPTURE_FIFO_PRIORITY
            ))
            .unwrap_or_else(|| "SCHED_OTHER".to_string()),
        pace_text(opts.pace_mbps),
    );
    handoff::spawn(socket, camera_id, cores, opts)
}

#[cfg(feature = "jxs")]
mod control;
#[cfg(feature = "jxs")]
mod handoff;
#[cfg(feature = "jxs")]
mod probe;
#[cfg(feature = "jxs")]
mod resend;
#[cfg(feature = "jxs")]
mod sessions;
#[cfg(feature = "jxs")]
mod state;
// vstack#58: the jumbo probe, its answers and the size switches
#[cfg(feature = "jxs")]
mod jumbo;
#[cfg(feature = "jxs")]
pub use resend::{ResendCounts, RESEND_SHARE_PCT};
#[cfg(feature = "jxs")]
mod raw_intake;

mod options;
pub use options::*;

mod raw;
pub use raw::{Offered, RawFrame, RawLayout};

mod link;
pub use link::LinkConfig;

mod socket;
pub(crate) use socket::{get_int_opt, set_int_opt};
pub use socket::{JxsSocket, PacedQueue, SliceSent};

mod pace_control;
pub use pace_control::PaceControl;

mod pacing;
#[cfg(feature = "jxs")]
use pacing::tighten_timer_slack;
pub use pacing::{monotonic_ns, sleep_until_monotonic_ns};

#[cfg(test)]
mod auto_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "jxs")]
    use std::net::UdpSocket;
    #[cfg(feature = "jxs")]
    use std::os::fd::AsRawFd;
    #[cfg(feature = "jxs")]
    use std::sync::atomic::Ordering;

    #[test]
    fn the_link_is_off_unless_the_target_is_set() {
        assert!(JxsSender::start(None, "CAM5").is_none());
        assert!(JxsSender::start(Some(""), "CAM5").is_none());
        assert!(JxsSender::start(Some("  "), "CAM5").is_none());
        // a malformed value is logged and stays off, never a panic
        assert!(JxsSender::start(Some("strih.lan"), "CAM5").is_none());
    }

    #[test]
    fn the_encoder_cores_are_the_off_capture_cores_unless_named_inside_them() {
        // a cambox: capture 3, capture-IRQ 2, the display cores 0-1
        let allowed = [0usize, 1];
        assert_eq!(select_encoder_cores(None, &allowed), Ok(vec![0, 1]));
        assert_eq!(select_encoder_cores(Some(" "), &allowed), Ok(vec![0, 1]));
        assert_eq!(select_encoder_cores(Some("1"), &allowed), Ok(vec![1]));
        assert_eq!(
            select_encoder_cores(Some("0-1\n"), &allowed),
            Ok(vec![0, 1])
        );
        // the capture core and its IRQ core are refused, naming the core
        let e = select_encoder_cores(Some("1-2"), &allowed).unwrap_err();
        assert!(e.contains("core 2"), "{e}");
        let e = select_encoder_cores(Some("3"), &allowed).unwrap_err();
        assert!(e.contains("core 3"), "{e}");
        assert!(select_encoder_cores(Some("x"), &allowed).is_err());
    }

    #[test]
    fn the_bpp_is_a_setting_with_a_default_and_a_bound() {
        assert_eq!(parse_bpp(None), Ok(4));
        assert_eq!(parse_bpp(Some(" ")), Ok(4));
        assert_eq!(parse_bpp(Some("6")), Ok(6));
        assert_eq!(parse_bpp(Some(" 8\n")), Ok(8));
        assert_eq!(parse_bpp(Some("12")), Ok(12));
        for bad in ["0", "13", "4.5", "-4", "x"] {
            let e = parse_bpp(Some(bad)).unwrap_err();
            assert!(e.contains(BPP_ENV), "{bad}: {e}");
        }
        // a refused value keeps the link (and the default), never turns it off
        assert!(
            JxsSender::start_with(None, "CAM5", Some("x")).is_none(),
            "no target: off"
        );
    }

    #[test]
    fn a_frame_in_flight_with_no_packet_for_two_seconds_is_a_wedged_encoder() {
        assert!(
            !encoder_wedged(0, 60_000),
            "nothing in flight: an idle link is no wedge"
        );
        assert!(!encoder_wedged(1, WEDGE_MS - 1));
        assert!(encoder_wedged(1, WEDGE_MS));
        assert!(encoder_wedged(2, 10 * WEDGE_MS));
    }

    #[test]
    fn one_slice_thread_per_encoder_core_within_bounds() {
        assert_eq!(
            slice_threads_for(&[0, 1]),
            2,
            "the N150: 2 cores, 2 slice threads"
        );
        assert_eq!(slice_threads_for(&[]), 1);
        assert_eq!(
            slice_threads_for(&[0, 1, 2, 3, 4, 5, 6, 7]),
            MAX_SLICE_THREADS as u32
        );
    }

    #[test]
    fn the_status_counters_drain_into_the_window_and_reset() {
        let s = Stats::default();
        s.dropped_busy.store(3, Ordering::Relaxed);
        s.note_convert(400_000);
        s.note_convert(600_000);
        s.in_flight.store(1, Ordering::Relaxed);
        s.in_flight_max.store(2, Ordering::Relaxed);
        let mut w = jxs_link::SendWindow::default();
        s.drain_into(&mut w);
        assert_eq!(w.dropped_busy, 3);
        assert_eq!((w.convert_count, w.convert_ms_max), (2, 0.6));
        assert!((w.convert_ms_sum - 1.0).abs() < 1e-9);
        assert_eq!(
            (w.in_flight_max, w.in_flight_cap),
            (2, FRAMES_IN_FLIGHT as u64)
        );
        let mut again = jxs_link::SendWindow::default();
        s.drain_into(&mut again);
        assert_eq!(again.dropped_busy, 0);
        assert_eq!(again.convert_count, 0);
        assert_eq!(
            again.in_flight_max, 1,
            "the next window starts from what is in flight now"
        );
    }

    /// A 60 fps emit stamp of slot `k` in second 1_761_730_000 (29.10.2026).
    #[cfg(feature = "jxs")]
    fn tc(k: i64) -> i64 {
        1_761_730_000 * 10_000_000 + k * 10_000_000 / 60
    }

    #[cfg(feature = "jxs")]
    fn jf(data: &[u8], w: u32, h: u32, timecode_100ns: i64, yuyv: bool) -> JxsFrame<'_> {
        JxsFrame {
            data,
            width: w,
            height: h,
            stride: w * 2,
            yuyv,
            timecode_100ns,
            capture_realtime_100ns: 0,
            emit_fps: 60,
            signal: None,
        }
    }

    #[cfg(feature = "jxs")]
    #[test]
    fn only_the_frames_on_the_strih_30_fps_grid_are_taken() {
        let (h, ready) = JxsHandoff::unstarted();
        let frame = vec![1u8; 64 * 8 * 2];
        for k in [1, 3] {
            h.offer(&jf(&frame, 64, 8, tc(k), true));
        }
        assert!(ready.try_recv().is_err(), "odd slots never go");
        assert_eq!(
            h.stats.convert_count.load(Ordering::Relaxed),
            0,
            "not even converted"
        );
        h.offer(&jf(&frame, 64, 8, tc(2), true));
        assert_eq!(ready.try_recv().unwrap().timecode_100ns, tc(2));
        assert_eq!(h.dropped_busy(), 0, "a skipped odd frame is no drop");
    }

    /// Issue 1387, the 1.11.2026 night soak: cam2's source runs slower than the grid, so the
    /// capture skips a 60 fps slot at every edge crossing and NDI gets ONE starvation repeat of
    /// the current frame stamped on it. A skipped EVEN slot left the 30 fps link without a
    /// frame and strih repeated the previous one (`stamp_gap` + `late_holds`). The odd-slot frame
    /// right after the hole fills it, stamped on the hole, like the NDI repeat.
    #[cfg(feature = "jxs")]
    #[test]
    fn the_frame_after_a_skipped_even_slot_fills_it() {
        let (h, ready) = JxsHandoff::unstarted();
        let frame = vec![1u8; 64 * 8 * 2];
        h.offer(&jf(&frame, 64, 8, tc(0), true));
        h.offer(&jf(&frame, 64, 8, tc(1), true));
        assert_eq!(ready.try_recv().unwrap().timecode_100ns, tc(0));
        assert!(
            ready.try_recv().is_err(),
            "an odd slot after a taken even one never goes"
        );
        // slot 2 skipped by the capture; slot 3 arrives
        h.offer(&jf(&frame, 64, 8, tc(3), true));
        let filled = ready.try_recv().expect("the hole is filled");
        assert_eq!(filled.timecode_100ns, tc(2), "stamped on the skipped slot");
        // the next even slot goes as before, and its odd neighbour never does
        h.free_tx.try_send(filled.pic).unwrap();
        h.offer(&jf(&frame, 64, 8, tc(4), true));
        h.offer(&jf(&frame, 64, 8, tc(5), true));
        assert_eq!(ready.try_recv().unwrap().timecode_100ns, tc(4));
        assert!(ready.try_recv().is_err());
        assert_eq!(h.dropped_busy(), 0);
    }

    /// Every fill is counted on the 5 s status line (`slot_fills=`), a busy-dropped even frame's
    /// slot is filled like a skipped one, and a fill that finds every picture busy is no fill.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_fill_is_counted_and_a_busy_dropped_even_frame_is_filled_too() {
        let (h, ready) = JxsHandoff::unstarted();
        let _spare = h.hold_spare(2);
        let frame = vec![1u8; 64 * 8 * 2];
        h.offer(&jf(&frame, 64, 8, tc(0), true));
        h.offer(&jf(&frame, 64, 8, tc(2), true));
        // both pictures in flight: slot 4 is dropped busy; one comes back, slot 5 fills slot 4
        h.offer(&jf(&frame, 64, 8, tc(4), true));
        assert_eq!(h.dropped_busy(), 1);
        let a = ready.try_recv().unwrap();
        assert_eq!(a.timecode_100ns, tc(0));
        h.free_tx.try_send(a.pic).unwrap();
        h.offer(&jf(&frame, 64, 8, tc(5), true));
        let b = ready.try_recv().unwrap();
        let c = ready.try_recv().unwrap();
        assert_eq!(b.timecode_100ns, tc(2));
        assert_eq!(
            c.timecode_100ns,
            tc(4),
            "the busy-dropped even slot is filled"
        );
        // both out again: slot 6 dropped busy, and slot 7's fill finds no picture either
        h.offer(&jf(&frame, 64, 8, tc(6), true));
        h.offer(&jf(&frame, 64, 8, tc(7), true));
        assert_eq!(h.dropped_busy(), 3);
        assert!(ready.try_recv().is_err(), "a busy fill is no fill");
        // pictures back; a capture-skipped slot 10 is filled from slot 11
        h.free_tx.try_send(b.pic).unwrap();
        h.free_tx.try_send(c.pic).unwrap();
        h.offer(&jf(&frame, 64, 8, tc(8), true));
        h.offer(&jf(&frame, 64, 8, tc(11), true));
        let d = ready.try_recv().unwrap();
        let e = ready.try_recv().unwrap();
        assert_eq!((d.timecode_100ns, e.timecode_100ns), (tc(8), tc(10)));
        let mut w = jxs_link::SendWindow::default();
        h.stats.drain_into(&mut w);
        assert_eq!(w.slot_fills, 2, "the two fills that were taken");
        assert!(
            w.status_line().contains(" slot_fills=2 "),
            "{}",
            w.status_line()
        );
        let mut again = jxs_link::SendWindow::default();
        h.stats.drain_into(&mut again);
        assert_eq!(again.slot_fills, 0, "the window resets it");
    }

    /// A fill keeps `handoff_age` about the frame's OWN slot (review of the slot fill): sampled
    /// against the hole's stamp, a fill read one emit slot (16.7 ms) older, so `handoff_age -
    /// capture_age` (the capture's phase in its slot) left its 0..16.7 ms band for that sample.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_fill_samples_the_handoff_age_against_the_frames_own_slot() {
        let (h, ready) = JxsHandoff::unstarted();
        let frame = vec![1u8; 64 * 8 * 2];
        h.offer(&jf(&frame, 64, 8, tc(0), true));
        // slot 2 skipped; slot 3 fills it
        h.offer(&jf(&frame, 64, 8, tc(3), true));
        assert_eq!(ready.try_recv().unwrap().timecode_100ns, tc(0));
        assert_eq!(ready.try_recv().unwrap().timecode_100ns, tc(2));
        let mut w = jxs_link::SendWindow::default();
        h.stats.drain_into(&mut w);
        assert_eq!(w.handoff_age.count, 2);
        // the two offers run microseconds apart: their ages differ by the two frames' own
        // stamps (slots 0 and 3, 50 ms), never by slot 0 and the hole (33.3 ms)
        let spread = w.handoff_age.max_100ns - w.handoff_age.min_100ns;
        assert!(
            (spread - 500_000).abs() < 50_000,
            "age spread {spread} x100 ns, want ~500000 (the frame's own slot 3)"
        );
    }

    /// No fill without a taken frame exactly one 30 fps slot before the hole: a start, a longer
    /// hole (a re-latch, a device hole) or a clock step keeps today's behaviour.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_start_or_a_longer_hole_is_never_filled() {
        let (h, ready) = JxsHandoff::unstarted();
        let frame = vec![1u8; 64 * 8 * 2];
        h.offer(&jf(&frame, 64, 8, tc(3), true));
        assert!(
            ready.try_recv().is_err(),
            "nothing taken yet: no fill at a start"
        );
        h.offer(&jf(&frame, 64, 8, tc(4), true));
        let first = ready.try_recv().unwrap();
        assert_eq!(first.timecode_100ns, tc(4));
        h.free_tx.try_send(first.pic).unwrap();
        // slots 5..=8 skipped: slot 9's even slot 8 is two 30 fps slots after the last taken
        h.offer(&jf(&frame, 64, 8, tc(9), true));
        assert!(ready.try_recv().is_err(), "a longer hole is not filled");
        // a clock step back
        h.offer(&jf(&frame, 64, 8, tc(-57), true));
        assert!(ready.try_recv().is_err());
    }

    #[cfg(feature = "jxs")]
    #[test]
    fn two_frames_are_taken_and_the_third_is_dropped_without_waiting() {
        let (h, ready) = JxsHandoff::unstarted();
        let _spare = h.hold_spare(2);
        let (w, ht) = (64u32, 8u32);
        let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i % 251) as u8).collect();
        // the ready queue is never drained here: a waiting offer would hang the test
        for k in [0, 2, 4] {
            h.offer(&jf(&frame, w, ht, tc(k), true));
        }
        assert_eq!(
            h.dropped_busy(),
            1,
            "two pictures in flight, the third frame dropped"
        );
        let a = ready.try_recv().expect("first");
        let b = ready.try_recv().expect("second");
        assert_eq!((a.timecode_100ns, b.timecode_100ns), (tc(0), tc(2)));
        // converted on hand-off: planar Y is every other source byte
        assert_eq!(
            a.pic.planes().y()[..4],
            [frame[0], frame[2], frame[4], frame[6]]
        );
        assert_eq!(a.pic.planes().u()[0], frame[1]);
        assert_eq!(a.pic.planes().v()[0], frame[3]);
        assert!(b.handed_off >= a.handed_off);
    }

    /// vstack#30: on strih-snv, while OBS started, one encode took 84 ms. At 30 fps that is
    /// more than two frame intervals (66.7 ms), so with two pictures the third frame found both
    /// busy (`dropped_busy=3`). A stalled encoder gives no picture back, so the pool alone decides
    /// what it absorbs: three frames handed over with no picture back are all taken, and only the
    /// fourth is dropped. The frames sent once the encoder resumes are covered by
    /// `two_frames_handed_over_back_to_back_are_both_in_flight` and the paced test.
    #[cfg(feature = "jxs")]
    #[test]
    fn three_frames_with_no_picture_back_are_all_taken() {
        let (h, ready) = JxsHandoff::unstarted();
        let frame = vec![1u8; 64 * 8 * 2];
        for k in [0, 2, 4] {
            h.offer(&jf(&frame, 64, 8, tc(k), true));
        }
        assert_eq!(
            h.dropped_busy(),
            0,
            "a frame was dropped while one encode took under three frame intervals"
        );
        let taken: Vec<i64> = std::iter::from_fn(|| ready.try_recv().ok())
            .map(|r| r.timecode_100ns)
            .collect();
        assert_eq!(taken, [tc(0), tc(2), tc(4)]);
        h.offer(&jf(&frame, 64, 8, tc(6), true));
        assert_eq!(h.dropped_busy(), 1, "the pool is bounded");
    }

    /// vstack#117: on strih-snv OBS ran short of CPU for ~100-140 ms at a time, and the program
    /// sender dropped the frame that found its three pictures busy. Its receiver holds an 800 ms
    /// resend reserve and pins that much later, so the link takes a stall of its whole pool: eight
    /// frames handed over with no picture back are all taken, only the ninth is dropped.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_link_with_a_receiver_reserve_takes_a_stall_of_eight_frames() {
        let opts = SenderOptions::new(BppMode::Fixed(8), None).with_resend(800, 0);
        let (h, ready) = JxsHandoff::unstarted_with(opts.frames_in_flight);
        let frame = vec![1u8; 64 * 8 * 2];
        for k in 0..8 {
            h.offer(&jf(&frame, 64, 8, tc(2 * k), true));
        }
        assert_eq!(
            h.dropped_busy(),
            0,
            "a frame was dropped while the stall stayed inside the reserve"
        );
        let taken: Vec<i64> = std::iter::from_fn(|| ready.try_recv().ok())
            .map(|r| r.timecode_100ns)
            .collect();
        assert_eq!(taken, (0..8).map(|k| tc(2 * k)).collect::<Vec<_>>());
        h.offer(&jf(&frame, 64, 8, tc(16), true));
        assert_eq!(h.dropped_busy(), 1, "the pool is bounded");
    }

    /// vstack#117: the status window's `in_flight=n/cap` names the link's own pool.
    #[cfg(feature = "jxs")]
    #[test]
    fn the_window_names_the_links_own_pool() {
        let (h, _ready) = JxsHandoff::unstarted_with(MAX_FRAMES_IN_FLIGHT);
        let mut w = jxs_link::SendWindow::default();
        h.stats.drain_into(&mut w);
        assert_eq!(w.in_flight_cap, MAX_FRAMES_IN_FLIGHT as u64);
        let (h, _ready) = JxsHandoff::unstarted_with(FRAMES_IN_FLIGHT);
        h.stats.drain_into(&mut w);
        assert_eq!(w.in_flight_cap, FRAMES_IN_FLIGHT as u64);
    }

    #[cfg(feature = "jxs")]
    #[test]
    fn a_returned_picture_is_reused_without_reallocating() {
        let (h, ready) = JxsHandoff::unstarted();
        let _spare = h.hold_spare(2);
        let frame = vec![1u8; 64 * 8 * 2];
        h.offer(&jf(&frame, 64, 8, tc(0), true));
        let first = ready.try_recv().unwrap();
        let ptr = first.pic.planes().y().as_ptr();
        h.free_tx.try_send(first.pic).unwrap();
        // the other picture is taken first (FIFO), then the returned one
        h.offer(&jf(&frame, 64, 8, tc(2), true));
        h.offer(&jf(&frame, 64, 8, tc(4), true));
        let _second = ready.try_recv().unwrap();
        let third = ready.try_recv().unwrap();
        assert_eq!(third.timecode_100ns, tc(4));
        assert_eq!(
            third.pic.planes().y().as_ptr(),
            ptr,
            "same buffer, no new allocation"
        );
        assert_eq!(h.dropped_busy(), 0);
    }

    /// `in_flight` counts a frame from its submit to its LAST packet (the slice-1b dev1 flood
    /// bench read `in_flight=1/2` while two frames were encoding: the count dropped when the
    /// packet thread picked the frame up, not when it was done).
    #[cfg(feature = "jxs")]
    #[test]
    fn two_frames_handed_over_back_to_back_are_both_in_flight() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_millis(20)))
            .unwrap();
        // room for both frames' bursts on loopback (the kernel caps it at net.core.rmem_max)
        set_int_opt(rx.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, 4 << 20);
        let port = rx.local_addr().unwrap().port();
        // both frames are converted and queued BEFORE the threads start, so the feeder hands
        // the second over microseconds after the first, whatever a debug build's conversion costs
        let (mut h, ready_rx) = JxsHandoff::unstarted();
        let (w, ht) = (1920u32, 544u32);
        let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i % 249) as u8).collect();
        h.offer(&jf(&frame, w, ht, tc(0), true));
        h.offer(&jf(&frame, w, ht, tc(2), true));
        assert_eq!(h.dropped_busy(), 0);
        let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
        assert!(h.start_threads(
            ready_rx,
            socket,
            5,
            vec![0, 1],
            SenderOptions::new(BppMode::Fixed(DEFAULT_BPP), None)
        ));
        // wait for both frames' last slice on the wire
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut b = [0u8; 2048];
        let mut done = std::collections::BTreeSet::new();
        while done.len() < 2 && std::time::Instant::now() < deadline {
            if let Ok(n) = rx.recv(&mut b) {
                if b[0] == jxs_link::fec::FEC_MAGIC {
                    continue;
                }
                let p = jxs_link::PacketHeader::decode(&b[..n]).unwrap();
                if p.slice_index + 1 == p.slice_count {
                    done.insert(p.timecode_100ns);
                }
            }
        }
        assert_eq!(done.len(), 2, "both frames sent");
        // the packet thread counts a frame out right after its last send
        while h.stats.in_flight.load(Ordering::Relaxed) > 0 && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            h.stats.in_flight.load(Ordering::Relaxed),
            0,
            "both frames finished"
        );
        assert_eq!(
            h.stats.in_flight_max.load(Ordering::Relaxed),
            2,
            "the second frame was submitted while the first one's slices were still going out"
        );
    }

    /// vstack#27: on strih-snv the frame-spread pace held a picture until its LAST packet left
    /// (~27 ms of wire at the 80 % spread), so a slow wire frame cost the next frame
    /// (`dropped_busy`). A paced frame's picture goes back to the pool once its last packet is
    /// coded, while its slices still go out on the schedule: a third frame handed over then is
    /// taken. At a fixed 100 Mb/s an 8 bpp 1080p frame needs ~170 ms of wire; the codec is done
    /// with it long before.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_paced_frame_frees_its_picture_once_coded_while_its_slices_still_go_out() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_millis(20)))
            .unwrap();
        set_int_opt(rx.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, 8 << 20);
        let port = rx.local_addr().unwrap().port();
        let (mut h, ready_rx) = JxsHandoff::unstarted();
        let _spare = h.hold_spare(2);
        let (w, ht) = (1920u32, 1080u32);
        let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i % 249) as u8).collect();
        // both pictures taken before the threads start
        h.offer(&jf(&frame, w, ht, tc(0), true));
        h.offer(&jf(&frame, w, ht, tc(2), true));
        assert_eq!(h.dropped_busy(), 0);
        let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
        let mut opts = SenderOptions::new(BppMode::Fixed(8), None);
        opts.pace_mbps = 100;
        // vstack#38: resends on, and no request comes: the frame goes out exactly as without
        opts.resend_frames = 3;
        assert!(h.start_threads(ready_rx, socket, 5, vec![0, 1], opts));
        // the first frame's picture comes back. Not told by `in_flight`: on a busy runner the
        // first frame was coded before the second was counted in, and it never read 2
        let back = h.free_rx.recv_timeout(std::time::Duration::from_secs(10));
        h.free_tx
            .try_send(back.expect("no picture came back"))
            .unwrap();
        // the first frame was still pacing then: its last slice has not arrived
        rx.set_nonblocking(true).unwrap();
        let mut b = [0u8; 2048];
        while let Ok(n) = rx.recv(&mut b) {
            if b[0] == jxs_link::fec::FEC_MAGIC {
                continue;
            }
            let p = jxs_link::PacketHeader::decode(&b[..n]).unwrap();
            assert!(
                p.slice_index + 1 < p.slice_count,
                "the first frame's picture came back only after its last slice left"
            );
        }
        h.offer(&jf(&frame, w, ht, tc(4), true));
        assert_eq!(h.dropped_busy(), 0, "the third frame found no free picture");
        // the paced frames are counted like any other on the status line, and still paced:
        // ~170 ms of wire each
        let deadline = std::time::Instant::now() + 2 * STATUS_PERIOD;
        let win = loop {
            assert!(std::time::Instant::now() < deadline, "no status window");
            let (seq, win) = *h.published.lock().unwrap();
            if seq > 0 {
                break win;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let line = win.status_line();
        assert!(win.frames >= 2 && win.wire_frames >= 2, "{line}");
        assert!(win.fec_sent > 0, "{line}");
        assert!(win.wire_ms_max > 100.0, "{line}");
        assert_eq!(win.send_errors, 0, "{line}");
        assert_eq!(
            win.resend,
            Some(jxs_link::ResendWindow::default()),
            "resends on, nothing asked: {line}"
        );
        // vstack#37: a paced window counts its trains: at least one burst each
        let p = win.pace_stats.expect("paced");
        assert!(p.train_bytes_max >= 16 * 1538, "{line}");
    }

    /// vstack#35: a real 1080p stream fills the slowest frame's split: the encoder pool's
    /// threads, its CPU while that frame was in flight, the packet thread's and the whole
    /// process's counters, and what reading them cost per frame (printed: the measured cost).
    #[cfg(feature = "jxs")]
    #[test]
    fn a_1080p_stream_splits_its_slowest_frame_and_prices_the_readings() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        set_int_opt(rx.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, 8 << 20);
        let port = rx.local_addr().unwrap().port();
        let (mut h, ready_rx) = JxsHandoff::unstarted();
        let (w, ht) = (1920u32, 1080u32);
        let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i % 249) as u8).collect();
        let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
        let opts = SenderOptions::new(BppMode::Fixed(6), None);
        assert!(h.start_threads(ready_rx, socket, 5, vec![], opts));
        let deadline = std::time::Instant::now() + 3 * STATUS_PERIOD;
        let mut k = 0;
        let win = loop {
            assert!(std::time::Instant::now() < deadline, "no status window");
            h.offer(&jf(&frame, w, ht, tc(k), true));
            k += 2;
            std::thread::sleep(std::time::Duration::from_millis(33));
            let (seq, win) = *h.published.lock().unwrap();
            if seq > 0 && win.frames > 0 {
                break win;
            }
        };
        let line = win.status_line();
        eprintln!("{line}");
        let pool = win.enc_threads.expect("the pool's threads were recorded");
        assert!(pool >= 3, "{line}");
        let s = win.slowest.expect("a slowest frame");
        assert_eq!(s.encode_ms, win.encode_ms_max, "{line}");
        assert!(s.coded_ms <= s.encode_ms && s.wait_ms >= 0.0, "{line}");
        // ms, not s or 1000 + s: a 1080p frame codes in a few ms, never seconds
        assert!(s.encode_ms < 500.0 && s.coded_ms > 1.0, "{line}");
        let cpu = s.enc_cpu_ms.expect("the pool's CPU was read");
        assert!(cpu > 0.0, "a 1080p frame costs the pool CPU: {line}");
        // the pool's threads cannot use more CPU than wall time each
        assert!(cpu <= s.coded_ms * pool as f64 + 1.0, "{line}");
        assert!(s.send.is_some() && s.whole_process.is_some(), "{line}");
        assert_eq!(win.probe_frames, win.frames, "every frame priced: {line}");
        assert!(win.probe_ns_max < 5_000_000, "{line}");
        assert_eq!(win.resend, None, "resends are off by default: {line}");
        assert!(win.pace_stats.is_some(), "the start spread paces: {line}");
    }

    /// Issue 1387, 1.11.2026 SNV event: the camboxes booted before their network, the link
    /// socket's connect failed with "Network is unreachable" and the link stayed off for good
    /// (every strih camera black on JPEG XS while NDI recovered). A target that cannot connect
    /// yet must be tried again until it connects, and its frames must then reach the receiver.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_target_that_cannot_connect_yet_is_retried_until_its_frames_arrive() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_millis(20)))
            .unwrap();
        set_int_opt(rx.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, 4 << 20);
        let target = format!("127.0.0.1:{}", rx.local_addr().unwrap().port());
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let tries = attempts.clone();
        let link = JxsSender::start_retrying(
            Some(&target),
            "CAM5",
            SenderOptions::new(BppMode::Fixed(DEFAULT_BPP), None),
            || true,
            move |t: &str| {
                if tries.fetch_add(1, Ordering::SeqCst) < 3 {
                    Err(std::io::Error::from_raw_os_error(libc::ENETUNREACH))
                } else {
                    JxsSocket::connect(t)
                }
            },
            std::time::Duration::from_millis(10),
        )
        .expect("a target that cannot connect yet keeps the link waiting, never off");
        let (w, ht) = (640u32, 128u32);
        let frame: Vec<u8> = (0..w * ht * 2).map(|i| (i % 249) as u8).collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut b = [0u8; 2048];
        let mut k = 0;
        let mut got = None;
        while got.is_none() && std::time::Instant::now() < deadline {
            link.offer(&jf(&frame, w, ht, tc(k), true));
            k += 2;
            if let Ok(n) = rx.recv(&mut b) {
                if b[0] != jxs_link::fec::FEC_MAGIC {
                    got = Some(jxs_link::PacketHeader::decode(&b[..n]).unwrap());
                }
            }
        }
        let p = got.expect("frames reach the receiver once the target connects");
        assert_eq!(p.camera_id, 5);
        assert!(
            attempts.load(Ordering::SeqCst) >= 4,
            "three failed tries, then the one that connected"
        );
        assert!(link.handoff().is_some());
    }

    /// The cpus a thread of this process may run on (`/proc/self/task/<tid>/status`).
    #[cfg(feature = "jxs")]
    fn threads_named(name: &str) -> Vec<Vec<usize>> {
        let mut out = Vec::new();
        for t in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
            let comm = std::fs::read_to_string(t.path().join("comm")).unwrap_or_default();
            if comm.trim() != name {
                continue;
            }
            let status = std::fs::read_to_string(t.path().join("status")).unwrap_or_default();
            if let Some(l) = status.lines().find(|l| l.starts_with("Cpus_allowed_list:")) {
                out.push(crate::affinity::parse_cpulist(
                    l.trim_start_matches("Cpus_allowed_list:"),
                ));
            }
        }
        out
    }

    /// The link's own threads and the encoder's (they inherit the feeder's) all stay on the cores
    /// the link was given: beside the capture core an encoder thread would cost its pictures.
    #[cfg(feature = "jxs")]
    #[test]
    fn every_sender_and_encoder_thread_runs_on_the_links_cores() {
        const THREADS: [&str; 6] = [
            "jxs-feed",
            "jxs-open",
            "jxs-send",
            "jxe-init",
            "jxe-pack",
            "jxe-final",
        ];
        let online = crate::affinity::online_cores();
        assert!(
            online.len() > 2,
            "needs a box with a core to spare: {online:?}"
        );
        let cores = online[..2].to_vec();
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let socket = JxsSocket::connect(&rx.local_addr().unwrap().to_string()).unwrap();
        let (mut h, ready_rx) = JxsHandoff::unstarted();
        let opts = SenderOptions::new(BppMode::Fixed(DEFAULT_BPP), None);
        assert!(h.start_threads(ready_rx, socket, 5, cores.clone(), opts));
        let frame = vec![1u8; 256 * 64 * 2];
        h.offer(&jf(&frame, 256, 64, tc(0), true));
        // a thread is visible by name before its first line pins it: wait for the pin
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut off;
        loop {
            off = THREADS
                .map(|name| (name, threads_named(name)))
                .into_iter()
                .filter(|(_, masks)| masks.is_empty() || masks.iter().any(|m| m != &cores))
                .collect::<Vec<_>>();
            if off.is_empty() || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(off.is_empty(), "not on {cores:?}: {off:?}");
    }

    /// A picture grows with the frame when only one side of it changed, too.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_frame_that_changed_one_side_gets_a_picture_of_its_own_size() {
        let (h, ready) = JxsHandoff::unstarted();
        let _spare = h.hold_spare(1);
        for (k, (w, ht)) in [(64u32, 8u32), (32, 8), (32, 16)].into_iter().enumerate() {
            let frame = vec![1u8; (w * ht * 2) as usize];
            h.offer(&jf(&frame, w, ht, tc(2 * k as i64), true));
            let r = ready.try_recv().expect("taken");
            let p = r.pic.planes();
            assert_eq!((p.width(), p.height()), (w, ht));
            h.free_tx.try_send(r.pic).unwrap();
        }
    }

    /// Review of the reconnect fix: while the link waits for its target, the start never holds
    /// the capture loop back (`start_retrying` returns at once, `offer` skips the frame), and
    /// the `jxs-connect` thread runs OFF the capture core. camera-box.service starts the whole
    /// process on the capture core (CPUAffinity=3), and this thread outlives the start, so it
    /// would otherwise wake every second next to the FIFO capture and spawn the encoder there.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_waiting_link_never_holds_the_capture_back_and_retries_off_the_capture_core() {
        let (expected, capture, _) = crate::affinity::off_capture_split();
        assert!(
            capture.is_some() && !expected.is_empty(),
            "needs a box with more than one core: {expected:?} {capture:?}"
        );
        let open = std::sync::Arc::new(AtomicBool::new(false));
        let gate = open.clone();
        let started = std::time::Instant::now();
        let link = JxsSender::start_retrying(
            Some("127.0.0.1:9"),
            "CAM5",
            SenderOptions::new(BppMode::Fixed(DEFAULT_BPP), None),
            || true,
            move |t: &str| {
                if gate.load(Ordering::SeqCst) {
                    JxsSocket::connect(t)
                } else {
                    Err(std::io::Error::from_raw_os_error(libc::ENETUNREACH))
                }
            },
            std::time::Duration::from_millis(10),
        )
        .expect("a waiting link");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "the start returned while the target still cannot connect"
        );
        assert!(
            link.handoff().is_none(),
            "no link before the target connects"
        );
        let frame = vec![1u8; 64 * 8 * 2];
        link.offer(&jf(&frame, 64, 8, tc(0), true));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        // The thread is visible by name before its first line pins it, so the read waits for the
        // pin; a thread that never pins itself still fails the assert below at the deadline.
        let mut seen = threads_named("jxs-connect");
        while (seen.is_empty() || seen.iter().any(|cpus| cpus != &expected))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
            seen = threads_named("jxs-connect");
        }
        assert!(!seen.is_empty(), "the retry thread runs");
        for cpus in &seen {
            assert_eq!(cpus, &expected, "jxs-connect runs off the capture core");
        }
        open.store(true, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while link.handoff().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            link.handoff().is_some(),
            "the link comes up once the target connects"
        );
    }

    /// vstack#58: a permitted link probes, switches its next frame to 8972 (socket, cut and
    /// receiver all follow) and the receiver reads it whole with no setting.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_permitted_link_switches_to_8972_and_the_receiver_reads_it_whole() {
        use crate::jxs_recv::{JxsReceiver, ReceiverConfig};
        let mut rx =
            JxsReceiver::bind(ReceiverConfig::new("127.0.0.1:0".parse().unwrap())).unwrap();
        let to = rx.local_addr().unwrap().to_string();
        let (mut h, ready_rx) = JxsHandoff::unstarted();
        let socket = JxsSocket::connect(&to).unwrap();
        let opts = SenderOptions::new(BppMode::Fixed(4), None)
            .with_datagram(crate::jxs_link::DatagramSize::JUMBO);
        assert!(h.start_threads(ready_rx, socket, 4, vec![], opts));
        let (w, ht) = (1920u32, 1080u32);
        let frame: Vec<u8> = (0..(w * ht * 2) as u64)
            .map(|i| ((i % 3840) / 15 + (i / 3840) / 9) as u8 ^ ((i * 7919) % 31) as u8)
            .collect();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut k = 0;
        while rx.totals().jumbo_dgrams < 100 && std::time::Instant::now() < end {
            h.offer(&jf(&frame, w, ht, tc(2 * k), true));
            k += 1;
            let turn = std::time::Instant::now() + std::time::Duration::from_millis(60);
            while std::time::Instant::now() < turn {
                let _ = rx.poll(std::time::Duration::from_millis(5));
            }
        }
        let t = rx.totals();
        assert!(t.jumbo_dgrams >= 100, "{t:?}");
        assert_eq!(t.malformed, 0, "every datagram on its grid: {t:?}");
        assert!(t.probes >= 1, "{t:?}");
    }

    /// vstack#58: the env permission reaches the link: a size that is neither 1472 nor 8972 keeps
    /// it off, 8972 starts it. nextest runs each test in its own process, so the env is this
    /// test's alone (the only reader is `env_settings`).
    #[cfg(feature = "jxs")]
    #[test]
    fn the_env_datagram_permission_starts_the_link_or_keeps_it_off() {
        std::env::set_var(TARGET_ENV, "127.0.0.1:9");
        std::env::set_var(jxs_link::DATAGRAM_ENV, "1500");
        let start = || {
            let env = JxsSender::env_settings();
            let target = env.target.clone().expect("a target");
            JxsSender::start_camera_link(
                target.as_deref(),
                "CAM5",
                &env,
                8,
                0,
                (1920, 1080),
                || true,
            )
        };
        assert!(start().is_none());
        std::env::set_var(jxs_link::DATAGRAM_ENV, "8972");
        let link = start().expect("8972 is a valid permission");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while link.handoff().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(link.handoff().is_some(), "the permitted link comes up");
        std::env::remove_var(TARGET_ENV);
        std::env::remove_var(jxs_link::DATAGRAM_ENV);
    }

    /// vstack#126: the config sets the bpp ceiling and the resends, everything else stays the
    /// box's own.
    #[test]
    fn a_config_changes_only_its_own_options() {
        let own = SenderOptions::new(BppMode::Auto { min: 4, max: 8 }, Some(7)).with_pace(400);
        let env = EnvSettings {
            target: Ok(None),
            options: Ok(own),
            resend_hold_ms: 0,
            resend_cap: 9,
        };
        let want = SenderOptions {
            bpp: BppMode::Auto { min: 4, max: 6 },
            ..own
        }
        .with_resend(150, 9)
        .with_picture(1280, 720);
        assert_eq!(env.options_for(6, 150, (1280, 720)), Ok(want));
        let refused = EnvSettings {
            options: Err("1500".into()),
            ..env
        };
        assert_eq!(refused.options_for(6, 0, (1, 1)), Err("1500".into()));
    }

    /// vstack#126: a link started in a running show finds its pictures ready: the capture thread
    /// allocates none.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_link_that_knows_its_frames_has_every_picture_sized_before_the_first_one() {
        let sizes = |opts: SenderOptions| {
            let h = JxsSender::start_with_options(Some("127.0.0.1:9"), "CAM5", opts).unwrap();
            h.hold_spare(0)
                .iter()
                .map(|p| (p.planes().width(), p.planes().height()))
                .collect::<Vec<_>>()
        };
        let opts = SenderOptions::new(BppMode::Fixed(4), None).with_resend(150, 0);
        assert_eq!(sizes(opts.with_picture(1920, 1080)), [(1920, 1080); 4]);
        assert_eq!(sizes(opts), [(0, 0); 4]);
    }

    /// vstack#126: a camera pointed at another receiver drops the link that never connected; its
    /// thread must not go on trying the old target (and bring its encoder up beside the new one).
    #[cfg(feature = "jxs")]
    #[test]
    fn a_dropped_link_stops_trying_its_target() {
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let tries = attempts.clone();
        let link = JxsSender::start_retrying(
            Some("127.0.0.1:9"),
            "CAM5",
            SenderOptions::new(BppMode::Fixed(DEFAULT_BPP), None),
            || true,
            move |_: &str| {
                tries.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::from_raw_os_error(libc::ENETUNREACH))
            },
            std::time::Duration::from_millis(10),
        )
        .expect("no route retries");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while attempts.load(Ordering::SeqCst) < 3 {
            assert!(std::time::Instant::now() < deadline, "the link retries");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drop(link);
        // one try may be under way at the drop
        let at_drop = attempts.load(Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(attempts.load(Ordering::SeqCst) <= at_drop + 1);
    }

    /// A target the link can never use (IPv6: `Unsupported`) is not retried: one try, off.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_target_the_link_can_never_use_is_tried_once_and_stays_off() {
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let tries = attempts.clone();
        let link = JxsSender::start_retrying(
            Some("127.0.0.1:9"),
            "CAM5",
            SenderOptions::new(BppMode::Fixed(DEFAULT_BPP), None),
            || true,
            move |_: &str| {
                tries.fetch_add(1, Ordering::SeqCst);
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "IPv6 only",
                ))
            },
            std::time::Duration::from_millis(10),
        );
        assert!(link.is_none());
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_retry_log_names_each_error_once_and_reminds_every_ten_minutes() {
        let mut log = RetryLog::seeded("Network is unreachable");
        for t in 2..RETRY_REMINDER_TRIES {
            assert_eq!(log.note(t, "Network is unreachable"), None, "try {t}");
        }
        assert!(log
            .note(RETRY_REMINDER_TRIES, "Network is unreachable")
            .unwrap()
            .contains("600 tries"));
        // two errors that alternate log once each, then only the reminder
        let mut log = RetryLog::seeded("A");
        assert!(log.note(2, "B").is_some());
        for t in 3..RETRY_REMINDER_TRIES {
            let e = if t % 2 == 0 { "A" } else { "B" };
            assert_eq!(log.note(t, e), None, "try {t}");
        }
        // at most RETRY_LOG_KINDS kinds are named
        let mut log = RetryLog::seeded("e0");
        let named = (1..20)
            .filter(|i| log.note(*i + 1, &format!("e{i}")).is_some())
            .count();
        assert_eq!(named, RETRY_LOG_KINDS - 1);
    }

    #[test]
    fn only_an_unusable_target_stops_the_retry() {
        use std::io::{Error, ErrorKind};
        assert!(connect_error_retries(&Error::from_raw_os_error(
            libc::ENETUNREACH
        )));
        assert!(connect_error_retries(&Error::from_raw_os_error(
            libc::EHOSTUNREACH
        )));
        assert!(connect_error_retries(&Error::from_raw_os_error(
            libc::EADDRNOTAVAIL
        )));
        assert!(connect_error_retries(&Error::new(
            ErrorKind::NotFound,
            "no address"
        )));
        assert!(!connect_error_retries(&Error::new(
            ErrorKind::Unsupported,
            "IPv6"
        )));
    }

    #[cfg(feature = "jxs")]
    #[test]
    fn a_frame_that_is_not_yuyv_or_does_not_fit_never_holds_a_picture() {
        let (h, ready) = JxsHandoff::unstarted();
        let frame = vec![1u8; 64 * 8 * 2];
        h.offer(&jf(&frame, 64, 8, tc(0), false));
        h.offer(&jf(&frame[..100], 64, 8, tc(2), true));
        assert!(ready.try_recv().is_err());
        assert!(h.stats.not_yuyv.load(Ordering::Relaxed));
        assert_eq!(h.stats.convert_errors.load(Ordering::Relaxed), 1);
        // both pictures are still free
        h.offer(&jf(&frame, 64, 8, tc(4), true));
        h.offer(&jf(&frame, 64, 8, tc(6), true));
        assert_eq!(h.dropped_busy(), 0);
    }

    #[cfg(not(feature = "jxs"))]
    #[test]
    fn a_build_without_the_codec_stays_off_even_with_a_target() {
        assert!(JxsSender::start(Some("127.0.0.1:9"), "CAM5").is_none());
    }

    /// Every thread ends, within 20 s: one that does not is a failure, never a test that hangs.
    #[cfg(feature = "jxs")]
    fn all_end(threads: Vec<std::thread::JoinHandle<()>>) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        for thread in threads {
            while !thread.is_finished() {
                assert!(std::time::Instant::now() < end, "a thread still runs");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            thread.join().unwrap();
        }
    }

    /// A link dropped without a close waits for its threads too: here a session that takes 1 s to
    /// open.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_dropped_hand_off_waits_for_its_threads() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = rx.local_addr().unwrap().port();
        let (mut h, ready_rx) = JxsHandoff::unstarted();
        let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
        let opts = SenderOptions {
            session_stall: std::time::Duration::from_secs(1),
            ..SenderOptions::new(BppMode::Fixed(4), None)
        };
        assert!(h.start_threads(ready_rx, socket, 5, vec![], opts));
        let start = std::time::Instant::now();
        h.offer(&jf(&vec![1u8; 256 * 64 * 2], 256, 64, tc(0), true));
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(h);
        assert!(start.elapsed() >= std::time::Duration::from_secs(1));
    }

    /// vstack#134: an encoder thread that hangs is handed over, not forgotten: the caller sees
    /// that the link is not gone yet.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_closed_link_hands_over_the_threads_that_still_run() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = rx.local_addr().unwrap().port();
        let start = |stall| {
            let (mut h, ready_rx) = JxsHandoff::unstarted();
            let socket = JxsSocket::connect(&format!("127.0.0.1:{port}")).unwrap();
            let opts = SenderOptions {
                session_stall: stall,
                ..SenderOptions::new(BppMode::Fixed(4), None)
            };
            assert!(h.start_threads(ready_rx, socket, 5, vec![], opts));
            h.offer(&jf(&vec![1u8; 256 * 64 * 2], 256, 64, tc(0), true));
            JxsLink::ready(h)
        };
        assert_eq!(start(std::time::Duration::ZERO).close().len(), 0);
        // its session takes 4 s to open: past the close's 2 s
        let link = start(std::time::Duration::from_secs(4));
        std::thread::sleep(std::time::Duration::from_millis(200));
        let left = link.close();
        assert!(!left.is_empty());
        all_end(left);
    }

    /// vstack#134: the camera went off while the name was looked up: the socket that comes of it
    /// starts no link, at the first try and at a later one.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_name_lookup_that_ends_after_the_off_opens_no_link() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = format!("127.0.0.1:{}", rx.local_addr().unwrap().port());
        for fails in [0, 1] {
            let on = Arc::new(AtomicBool::new(true));
            let (asked, off, mut tries) = (on.clone(), on.clone(), 0);
            let link = JxsSender::start_retrying(
                Some(&to),
                "CAM5",
                SenderOptions::new(BppMode::Fixed(4), None),
                move || asked.load(Ordering::Relaxed),
                move |target: &str| {
                    tries += 1;
                    if tries <= fails {
                        return Err(std::io::Error::from_raw_os_error(libc::ENETUNREACH));
                    }
                    off.store(false, Ordering::Relaxed); // the off comes during the lookup
                    JxsSocket::connect(target)
                },
                std::time::Duration::from_millis(5),
            );
            assert_eq!(link.is_some(), fails > 0);
            if let Some(link) = link {
                let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while !link.connector.as_ref().unwrap().is_finished() {
                    assert!(std::time::Instant::now() < end, "the retry goes on");
                    assert!(link.handoff().is_none());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert!(link.handoff().is_none());
            }
        }
    }

    /// vstack#134: closing a link that waits for its next try ends the wait at once.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_closed_link_does_not_wait_out_the_retry() {
        let link = JxsSender::start_retrying(
            Some("127.0.0.1:9"),
            "CAM5",
            SenderOptions::new(BppMode::Fixed(4), None),
            || true,
            |_: &str| Err(std::io::Error::from_raw_os_error(libc::ENETUNREACH)),
            std::time::Duration::from_secs(600),
        )
        .unwrap();
        let start = std::time::Instant::now();
        let left = link.close();
        assert_eq!(left.len(), 1);
        all_end(left);
        assert!(start.elapsed() < std::time::Duration::from_secs(60));
    }

    /// vstack#134: connected, but no frame took the hand-off before the close: it goes back to the
    /// connecting thread, which ends only after the link's own threads.
    #[cfg(feature = "jxs")]
    #[test]
    fn a_link_nobody_took_is_closed_by_the_thread_that_connected_it() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = format!("127.0.0.1:{}", rx.local_addr().unwrap().port());
        let (done, connected) = std::sync::mpsc::channel();
        let mut tries = 0;
        let link = JxsSender::start_retrying(
            Some(&to),
            "CAM5",
            SenderOptions::new(BppMode::Fixed(4), None),
            || true,
            move |target: &str| {
                tries += 1;
                if tries == 1 {
                    return Err(std::io::Error::from_raw_os_error(libc::ENETUNREACH));
                }
                let socket = JxsSocket::connect(target);
                done.send(()).unwrap();
                socket
            },
            std::time::Duration::from_millis(5),
        )
        .unwrap();
        connected.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        let left = link.close();
        assert_eq!(left.len(), 1);
        all_end(left);
    }
}
