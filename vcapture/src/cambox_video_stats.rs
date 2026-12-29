//! Issue 1540 slice 2 -- the cambox side of the dcontroller video-monitoring contract (schema 1):
//! cumulative per-node + per-connection counters, served read-only on `:8896/video.json` by
//! [`crate::cambox_video_http`].
//!
//! The capture loop already counts everything, but only per 5-s report window, and resets it:
//! `Streaming: N sent, M captured` (`frame_count` / `emit_count`), the decimation gate's
//! starvation repeats + blind sheds, and the JPEG XS sender's per-window `SendWindow` (the
//! `jxs send: ...` line). This module keeps the RUNNING TOTALS:
//!
//! - the capture thread folds each finished window in ([`CamboxVideoCounters::note_capture_window`],
//!   [`CamboxVideoCounters::note_jxs_window`]): a handful of Relaxed `fetch_add`s once per 5 s,
//!   never per frame, never a lock, so the realtime path cannot wait on a reader;
//! - the HTTP thread reads a [`CounterSnapshot`] and maps it with the pure [`render_json`].
//!
//! A snapshot reads its atomics one by one, so a read that races a window fold may see one window
//! of one counter and not yet of another. The consumer takes deltas every 5-10 s; the next read is
//! consistent again. Counters are cumulative since `run_start` (the process start), so a
//! camera-box restart shows as a new `run_start` / `run_id` and counters from zero.
//!
//! Field names follow the draft on issue 1540 (comment 7034656554); the decisions where it was
//! open are recorded in the slice-2 design comment (7126682640). Burn (probe/E2E) mode moves the
//! JPEG XS link to the burn thread, where the capture loop cannot read its windows: the `jxs`
//! record then stays `connected: false` (probe builds only).
//!
//! Issue 1543 adds the vstack#58 jumbo state to the `jxs` record (`datagram`, `jumbo_state`
//! `off|try|on`, `jumbo_ups`, `jumbo_downs`, `jumbo_down_last`, `probes_sent`, `probes_answered`).
//! vstack keeps those cumulative since the link opened, so each fold STORES the newest window's
//! values instead of adding them.
//!
//! Issue 1592 adds the camera's INPUT at the top level (the 12.12.2026 concert: cam4 ran on the
//! Teradek receiver's 1280x720 @ 25 fps and cam1 / cam3 went black, and nothing outside the box could
//! tell): `capture_format` (`width`, `height`, `fps`: the format negotiated at the open), and the
//! newest 5-s window's `capture_fps`, `luma_p99`, `black` ([`crate::luma_levels::is_black`]) and
//! `capture_window_at` (when that window ended, so a reader can tell a stalled capture). Null until
//! known. Additive keys: the schema stays 1 (dcontroller refuses a newer one).
//!
//! vstack#93 (camera-box#1387) tells the grid's repeats apart from lost pictures: `capture_lost` is
//! the emit grid's repeats whatever their cause (a source clock slower than the grid, or a picture
//! the card never delivered). The top level also carries `capture_gap_pictures` (pictures missing in the
//! capture timestamps beyond the sequence gaps, `av_capture::picture_gaps`: a late frame is no
//! loss, a stall is all its periods), `capture_lost_pictures` (`capture_dropped` +
//! `capture_gap_pictures`: the pictures the device never delivered; corrupted buffers are
//! `capture_corrupted`) and `source_rate_ppm`: the source's frame rate against the EMIT grid,
//! negative = slower, +1 000 000 on a box that captures 60 and emits 30; `null` with no
//! genlock grid and for the first minute after the phase fit (re-)seeds. A loss gate reads
//! `capture_lost_pictures`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use av_ndi::library::NdiLibrary as Library;
use serde_json::{json, Value};

/// The contract's schema number; a renamed or removed field, or a changed meaning, moves it. An
/// added key does not (issue 1543 added the jumbo keys to the `jxs` record under schema 1: a
/// reader ignores a key it does not know).
pub const SCHEMA: u32 = 1;

/// No source rate known (an `i64` sentinel, so a tiny negative rate is never read as none).
const PPM_NONE: i64 = i64::MIN;

/// The port the endpoint listens on unless `CAMERA_BOX_VIDEO_STATS_PORT` says otherwise.
pub const DEFAULT_PORT: u16 = 8896;

/// The env var naming the port; `0` turns the endpoint off.
pub const PORT_ENV: &str = "CAMERA_BOX_VIDEO_STATS_PORT";

/// The served path.
pub const PATH: &str = "/video.json";

/// The port from the env value: unset or empty = [`DEFAULT_PORT`], `0` = off (`None`), a number =
/// that port, anything else = `Err` with the text to log (the caller then keeps the default).
pub fn port_from_env(value: Option<&str>) -> Result<Option<u16>, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(Some(DEFAULT_PORT)),
        Some(v) => match v.parse::<u16>() {
            Ok(0) => Ok(None),
            Ok(p) => Ok(Some(p)),
            Err(_) => Err(format!(
                "{PORT_ENV}={v:?} is not a port number -- serving on {DEFAULT_PORT} (issue 1540)"
            )),
        },
    }
}

/// One finished capture-loop report window (the values the `Streaming:` line prints).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureWindow {
    /// Frames captured in the window (`captured`).
    pub captured: u64,
    /// Frames sent to NDI in the window (`sent`, starvation repeats included).
    pub sent: u64,
    /// The device's capture-dropped count, CUMULATIVE since the capture opened.
    pub capture_dropped_total: u64,
    /// The device's corrupted-buffer count, CUMULATIVE since the capture opened.
    pub corrupted_total: u64,
    /// Starvation last-frame repeats emitted in the window (a repeated frame on the output).
    pub starvation_repeats: u64,
    /// Blind-pacing sheds in the window (a unique captured frame not emitted).
    pub blind_shed: u64,
    /// vstack#97: NDI frames the `ndi-send` thread finished in the window; None when the frames
    /// went out where they were emitted (the cam1 burn thread), so `sent` is what NDI sent.
    pub ndi_sent: Option<u64>,
    /// vstack#97: NDI frames a newer frame replaced while they waited for a late send (in `sent`,
    /// never on the wire; the capture and JPEG XS lost none of them).
    pub ndi_dropped: u64,
    /// vstack#173: the NDI output was off for the window or a part of it, so what it sent tells nothing.
    pub ndi_off: bool,
}

/// Issue 1592: the input side of one finished capture report window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InputWindow {
    /// Frames captured per second over the window (the `Streaming:` line's captured fps).
    pub fps: f64,
    /// The 99th luma percentile of the newest sampled frame (`capture luma:`), `None` before one.
    pub luma_p99: Option<u8>,
    /// When the window ended, unix milliseconds.
    pub at_unix_ms: u64,
}

/// The counters of one finished JPEG XS send window, taken from the vstack `SendWindow`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct JxsWindow {
    pub frames: u64,
    pub slices: u64,
    pub bytes: u64,
    pub dropped_busy: u64,
    pub send_errors: u64,
    pub encode_errors: u64,
    pub slot_fills: u64,
    pub fec_sent: u64,
    pub fec_repaired: u64,
    pub bpp: u32,
    pub pace_mbps: u32,
    /// Picture handed to the encoder -> its last packet sent, summed over the window's frames.
    pub encode_ms_sum: f64,
    /// Issue 1543 / vstack#58: the link's datagram size and its jumbo probes and switches,
    /// CUMULATIVE since the link opened (stored, never summed).
    pub jumbo: crate::jxs_link::JumboWindow,
    /// vstack#98: the window's length, whether the bpp is automatic, the slices the receiver's
    /// reports say it lost in the window, the receiver's cap (0 = none), and the automatic bpp's
    /// last step DOWN reason while it has not stepped up since (`None` = clean or fixed).
    pub window_s: f64,
    pub auto: bool,
    pub rx_slices_lost: u64,
    pub rx_late_frames: u64,
    pub rx_bpp_cap: u32,
    pub stepped_down: Option<&'static str>,
    /// The receiver reports read in the window: none means its loss and cap are unknown.
    pub reports: u64,
}

/// vstack#98: one send window's link quality, published whole so a status read never pairs one
/// window's bpp with another's step or loss.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JxsQuality {
    pub bpp: u32,
    /// Frames a second in thousandths (`None` for a window of no length).
    pub fps_milli: Option<u64>,
    /// The slices the receiver's reports say it lost (`None` = no report in the window).
    pub lost: Option<u64>,
    pub auto: bool,
    /// The receiver's cap (0 = none, or no report in the window).
    pub cap: u32,
    /// The automatic bpp's step-down reason while it has not stepped up since.
    pub stepped_down: Option<&'static str>,
    /// The frames the sender itself dropped: every picture was in use, or the encoder failed.
    pub dropped: u64,
    /// The frames the receiver's reports say it decoded late.
    pub late: u64,
    /// The window's length in ms.
    pub window_ms: u64,
}

impl JxsWindow {
    /// The fields this contract reads from one vstack send window.
    pub fn from_send_window(w: &crate::jxs_link::SendWindow) -> Self {
        Self {
            frames: w.frames,
            slices: w.slices,
            bytes: w.bytes,
            dropped_busy: w.dropped_busy,
            send_errors: w.send_errors,
            encode_errors: w.encode_errors,
            slot_fills: w.slot_fills,
            fec_sent: w.fec_sent,
            fec_repaired: w.fec_repaired,
            bpp: w.bpp,
            pace_mbps: w.pace_mbps,
            encode_ms_sum: w.encode_ms_sum,
            jumbo: w.jumbo,
            window_s: w.window_s,
            auto: w.auto,
            rx_slices_lost: w.rx_slices_lost,
            rx_late_frames: w.rx_late_frames,
            rx_bpp_cap: w.rx_bpp_cap,
            stepped_down: w.bpp_reason.and_then(step_down_word),
            reports: w.reports,
        }
    }

    /// The window's link quality (vstack#98).
    pub fn quality(&self) -> JxsQuality {
        let reported = self.reports > 0;
        JxsQuality {
            bpp: self.bpp,
            fps_milli: self.fps().map(|f| (f * 1000.0).round() as u64),
            lost: reported.then_some(self.rx_slices_lost),
            auto: self.auto,
            cap: if reported { self.rx_bpp_cap } else { 0 },
            stepped_down: self.stepped_down,
            dropped: self.dropped_busy + self.encode_errors,
            late: self.rx_late_frames,
            window_ms: (self.window_s * 1000.0).round() as u64,
        }
    }

    /// The window's frames a second, `None` for a window of no length.
    pub fn fps(&self) -> Option<f64> {
        (self.window_s > 0.0).then(|| self.frames as f64 / self.window_s)
    }

    /// The window's mean encode-to-last-send delay in microseconds, `None` without a frame.
    pub fn latency_us(&self) -> Option<u64> {
        (self.frames > 0).then(|| (self.encode_ms_sum * 1000.0 / self.frames as f64).round() as u64)
    }
}

/// vstack#98: the automatic bpp's step-down reasons, as its status line names them (a step up is
/// `clean-<n>s`, no step down).
pub const STEP_DOWN_REASONS: [&str; 6] = [
    "dropped-frame",
    "encode-slow",
    "receiver-loss",
    "receiver-late",
    "receiver-cap",
    "congestion",
];

/// The word of a step reason that is a step down (`None` for a step up).
fn step_down_word(r: crate::jxs_auto_bpp::StepReason) -> Option<&'static str> {
    use crate::jxs_auto_bpp::StepReason;
    let i = match r {
        StepReason::Clean { .. } => return None,
        StepReason::DroppedFrame => 0,
        StepReason::EncodeSlow => 1,
        StepReason::ReceiverLoss => 2,
        StepReason::ReceiverLate => 3,
        StepReason::ReceiverCap => 4,
        StepReason::Congestion => 5,
    };
    Some(STEP_DOWN_REASONS[i])
}

/// "No value" in the atomics that hold an optional number.
const NONE: u64 = u64::MAX;

/// vstack#114: one 5-s window of the frame tap (`crate::frame_tap_feed`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameTapWindow {
    /// The socket is open (false: it could not be made, the journal says why).
    pub listening: bool,
    /// A reader is attached at the window's end.
    pub attached: bool,
    /// Frames put into the tap.
    pub frames: u64,
    /// Frames an attached reader did not get: not YUYV, or not the size the tap was made for.
    pub refused: u64,
    /// The time one copy took on the capture thread, over the window's frames.
    pub copy_us_avg: u64,
    pub copy_us_max: u64,
}

impl FrameTapWindow {
    fn to_json(self) -> Value {
        json!({
            "listening": self.listening,
            "attached": self.attached,
            "frames": self.frames,
            "refused": self.refused,
            "copy_us_avg": self.copy_us_avg,
            "copy_us_max": self.copy_us_max,
        })
    }
}

/// The running totals, shared between the capture thread (writer) and the HTTP thread (reader).
#[derive(Debug)]
pub struct CamboxVideoCounters {
    /// vstack#106: the cameraman HDMI preview, written by the display thread.
    display: std::sync::Arc<crate::display_status::DisplayStatus>,
    /// vstack#114: the frame tap, `None` until its first window.
    frame_tap: Mutex<Option<FrameTapWindow>>,
    capture_frames: AtomicU64,
    capture_lost: AtomicU64,
    capture_dropped: AtomicU64,
    capture_corrupted: AtomicU64,
    /// vstack#134: what the device's own counts had reached at each off (they start anew with
    /// each open): dropped, corrupted, gap pictures.
    device_before: [AtomicU64; 3],
    /// When the capture side last started, on the counters' clock (0 = with the counters).
    capture_since_mono_ms: AtomicU64,
    emit_frames: AtomicU64,
    ndi_duplicated: AtomicU64,
    ndi_skipped: AtomicU64,
    ndi_dropped_busy: AtomicU64,
    ndi_sent: AtomicU64,
    jxs_connected_at_ms: AtomicU64,
    /// When the running link was started, on the counters' clock (0 = with the counters).
    jxs_since_mono_ms: AtomicU64,
    /// Frames the links before this one dropped busy (the node's total goes on).
    jxs_dropped_before: AtomicU64,
    jxs_frames: AtomicU64,
    jxs_slices: AtomicU64,
    jxs_bytes: AtomicU64,
    jxs_dropped_busy: AtomicU64,
    jxs_send_errors: AtomicU64,
    jxs_encode_errors: AtomicU64,
    jxs_slot_fills: AtomicU64,
    jxs_fec_sent: AtomicU64,
    jxs_fec_repaired: AtomicU64,
    jxs_windows: AtomicU64,
    jxs_windows_unread: AtomicU64,
    jxs_last_seq: AtomicU64,
    jxs_bpp: AtomicU64,
    jxs_pace_mbps: AtomicU64,
    jxs_latency_us: AtomicU64,
    jxs_datagram: AtomicU64,
    jxs_jumbo_state: AtomicU64,
    jxs_jumbo_ups: AtomicU64,
    jxs_jumbo_downs: AtomicU64,
    jxs_jumbo_down_last: AtomicU64,
    jxs_probes_sent: AtomicU64,
    jxs_probes_answered: AtomicU64,
    capture_width: AtomicU64,
    capture_height: AtomicU64,
    capture_fps_milli: AtomicU64,
    window_fps_milli: AtomicU64,
    window_luma_p99: AtomicU64,
    camera_rate_wrong: AtomicBool,
    window_at_ms: AtomicU64,
    /// vstack#91: the status judges the NEWEST windows on a monotonic clock (ms since `origin`),
    /// never the run's totals or the wall clock (a stepped clock must not move the verdict).
    origin: std::time::Instant,
    window_mono_ms: AtomicU64,
    window_captured: AtomicU64,
    window_sent: AtomicU64,
    jxs_window_mono_ms: AtomicU64,
    jxs_window_frames: AtomicU64,
    /// vstack#98: the newest JPEG XS window's link quality, whole.
    jxs_quality: Mutex<Option<JxsQuality>>,
    /// vstack#93: pictures missing in the capture timestamps beyond the sequence gaps
    /// (`av_capture::picture_gaps`), and the source against the emit grid (thousandths of a ppm,
    /// [`PPM_NONE`] = not known).
    capture_gap_pictures: AtomicU64,
    source_rate_ppm_milli: std::sync::atomic::AtomicI64,
}

impl Default for CamboxVideoCounters {
    fn default() -> Self {
        let z = || AtomicU64::new(0);
        Self {
            display: std::sync::Arc::default(),
            frame_tap: Mutex::new(None),
            capture_frames: z(),
            capture_lost: z(),
            capture_dropped: z(),
            capture_corrupted: z(),
            device_before: [z(), z(), z()],
            capture_since_mono_ms: z(),
            emit_frames: z(),
            ndi_duplicated: z(),
            ndi_skipped: z(),
            ndi_dropped_busy: z(),
            ndi_sent: z(),
            jxs_connected_at_ms: AtomicU64::new(NONE),
            jxs_since_mono_ms: z(),
            jxs_dropped_before: z(),
            jxs_frames: z(),
            jxs_slices: z(),
            jxs_bytes: z(),
            jxs_dropped_busy: z(),
            jxs_send_errors: z(),
            jxs_encode_errors: z(),
            jxs_slot_fills: z(),
            jxs_fec_sent: z(),
            jxs_fec_repaired: z(),
            jxs_windows: z(),
            jxs_windows_unread: z(),
            jxs_last_seq: z(),
            jxs_bpp: AtomicU64::new(NONE),
            jxs_pace_mbps: AtomicU64::new(NONE),
            jxs_latency_us: AtomicU64::new(NONE),
            jxs_datagram: AtomicU64::new(NONE),
            jxs_jumbo_state: AtomicU64::new(NONE),
            jxs_jumbo_ups: z(),
            jxs_jumbo_downs: z(),
            jxs_jumbo_down_last: AtomicU64::new(NONE),
            jxs_probes_sent: z(),
            jxs_probes_answered: z(),
            capture_width: AtomicU64::new(NONE),
            capture_height: AtomicU64::new(NONE),
            capture_fps_milli: AtomicU64::new(NONE),
            window_fps_milli: AtomicU64::new(NONE),
            window_luma_p99: AtomicU64::new(NONE),
            camera_rate_wrong: AtomicBool::new(false),
            window_at_ms: AtomicU64::new(NONE),
            origin: std::time::Instant::now(),
            window_mono_ms: AtomicU64::new(NONE),
            window_captured: AtomicU64::new(NONE),
            window_sent: AtomicU64::new(NONE),
            jxs_window_mono_ms: AtomicU64::new(NONE),
            jxs_window_frames: AtomicU64::new(NONE),
            jxs_quality: Mutex::new(None),
            capture_gap_pictures: AtomicU64::new(0),
            source_rate_ppm_milli: std::sync::atomic::AtomicI64::new(PPM_NONE),
        }
    }
}

/// A rate in thousandths, rounded (`None` = [`NONE`]: not a finite, non-negative number).
fn milli(fps: f64) -> u64 {
    if fps.is_finite() && fps >= 0.0 {
        ((fps * 1000.0).round() as u64).min(NONE - 1)
    } else {
        NONE
    }
}

fn from_milli(m: u64) -> f64 {
    m as f64 / 1000.0
}

fn add(a: &AtomicU64, v: u64) {
    a.fetch_add(v, Ordering::Relaxed);
}

fn get(a: &AtomicU64) -> u64 {
    a.load(Ordering::Relaxed)
}

fn opt(a: &AtomicU64) -> Option<u64> {
    Some(get(a)).filter(|v| *v != NONE)
}

/// The jumbo state words of the vstack sender status line (`jumbo=off|try|on`): `off` = the link
/// may not try jumbo (no `CAMERA_BOX_JXS_DATAGRAM=8972`), `try` = permitted but on 1472 (no probe
/// passed yet, or fallen back), `on` = sending 8972.
pub const JUMBO_STATES: [&str; 3] = ["off", "try", "on"];

/// The reasons a link fell back to 1472 (vstack `DownReason` display words).
pub const JUMBO_DOWN_REASONS: [&str; 3] = ["probe-lost", "send-refused", "loss"];

fn jumbo_state_code(j: &crate::jxs_link::JumboWindow) -> u64 {
    match (j.permitted, j.size.is_jumbo()) {
        (false, _) => 0,
        (true, false) => 1,
        (true, true) => 2,
    }
}

fn jumbo_down_code(r: crate::jxs_link::DownReason) -> u64 {
    use crate::jxs_link::DownReason;
    match r {
        DownReason::ProbeLost => 0,
        DownReason::SendRefused => 1,
        DownReason::Loss => 2,
    }
}

fn word(a: &AtomicU64, words: &[&'static str]) -> Option<&'static str> {
    opt(a).and_then(|c| words.get(c as usize).copied())
}

impl CamboxVideoCounters {
    /// Counters that serve `display`, the state the display thread writes (vstack#106).
    pub fn with_display(display: std::sync::Arc<crate::display_status::DisplayStatus>) -> Self {
        Self {
            display,
            ..Self::default()
        }
    }

    /// Fold one finished capture report window in. `capture_lost` adds the window's frame-loss
    /// term `max(0, sent - captured)` (the leg-health definition: an over-rate window is no loss).
    pub fn note_capture_window(&self, w: &CaptureWindow) {
        add(&self.capture_frames, w.captured);
        add(&self.emit_frames, w.sent);
        add(&self.capture_lost, w.sent.saturating_sub(w.captured));
        if !w.ndi_off {
            add(&self.ndi_duplicated, w.starvation_repeats);
            add(&self.ndi_skipped, w.blind_shed);
        }
        // vstack#97: one counter for what NDI sent, so `frames_sent` never steps back
        let ndi_sent = w.ndi_sent.unwrap_or(if w.ndi_off { 0 } else { w.sent });
        add(&self.ndi_sent, ndi_sent);
        add(&self.ndi_dropped_busy, w.ndi_dropped);
        self.window_captured.store(w.captured, Ordering::Relaxed);
        // the status judges the NDI output by what actually went out (vstack#97)
        let judged = if w.ndi_off { NONE } else { ndi_sent };
        self.window_sent.store(judged, Ordering::Relaxed);
        // the device counters are cumulative already: the newest value
        self.capture_dropped
            .store(w.capture_dropped_total, Ordering::Relaxed);
        self.capture_corrupted
            .store(w.corrupted_total, Ordering::Relaxed);
    }

    /// Issue 1592: the capture format negotiated at the open (the rate is `fps_num / fps_den`, a
    /// zero denominator = no rate). Called once, before the capture loop.
    pub fn note_capture_format(&self, width: u32, height: u32, fps_num: u32, fps_den: u32) {
        self.capture_width
            .store(u64::from(width), Ordering::Relaxed);
        self.capture_height
            .store(u64::from(height), Ordering::Relaxed);
        let fps = if fps_den == 0 {
            NONE
        } else {
            (u64::from(fps_num) * 1000 + u64::from(fps_den) / 2) / u64::from(fps_den)
        };
        self.capture_fps_milli.store(fps, Ordering::Relaxed);
    }

    /// vstack#190: at each window, whether the camera's rate is one the rig cannot use
    /// ([`crate::camera_rate::CameraRate::wrong`]).
    pub fn note_camera_rate(&self, wrong: bool) {
        self.camera_rate_wrong.store(wrong, Ordering::Relaxed);
    }

    /// Issue 1592: the newest finished report window's input (once per 5-s window, never per frame).
    pub fn note_capture_input(&self, w: &InputWindow) {
        self.window_fps_milli.store(milli(w.fps), Ordering::Relaxed);
        self.window_luma_p99
            .store(w.luma_p99.map_or(NONE, u64::from), Ordering::Relaxed);
        self.window_at_ms
            .store(w.at_unix_ms.min(NONE - 1), Ordering::Relaxed);
        self.window_mono_ms.store(self.mono_ms(), Ordering::Relaxed);
    }

    /// vstack#93: at each window, the pictures missing in the timestamps so far and the source
    /// against the emit grid (`CapturePhase::source_rate_ppm`).
    pub fn note_capture_clock(&self, gap_pictures_total: u64, source_rate_ppm: Option<f64>) {
        self.capture_gap_pictures
            .store(gap_pictures_total, Ordering::Relaxed);
        let milli = source_rate_ppm
            .filter(|p| p.is_finite())
            // an absurd reading saturates to PPM_NONE: unknown
            .map_or(PPM_NONE, |p| (p * 1000.0).round() as i64);
        self.source_rate_ppm_milli.store(milli, Ordering::Relaxed);
    }

    /// vstack#114: fold one finished window of the frame tap in: its counts add up, its state
    /// and copy time are the newest window's.
    pub fn note_frame_tap(&self, w: &FrameTapWindow) {
        let mut held = self.frame_tap.lock().unwrap_or_else(|e| e.into_inner());
        let before = held.unwrap_or_default();
        *held = Some(FrameTapWindow {
            frames: before.frames.saturating_add(w.frames),
            refused: before.refused.saturating_add(w.refused),
            ..*w
        });
    }

    /// ms on the counters' monotonic clock (0 = when they were made).
    fn mono_ms(&self) -> u64 {
        // ms since this process made its counters: far below the NONE sentinel
        self.origin.elapsed().as_millis() as u64
    }

    /// The JPEG XS link socket is up (its counters start here). Only the first call counts.
    pub fn note_jxs_connected(&self, now_unix_ms: u64) {
        let _ = self.jxs_connected_at_ms.compare_exchange(
            NONE,
            now_unix_ms.min(NONE - 1),
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    /// Fold the JPEG XS window published as sequence `seq` (vstack `take_window`, once per
    /// window, numbered from 1). A sequence that jumps past the next one means a window was
    /// published and replaced before it was read: each such window (the first ones too) is counted
    /// in `windows_unread`, never guessed.
    pub fn note_jxs_window(&self, seq: u64, w: &JxsWindow) {
        let last = self.jxs_last_seq.swap(seq, Ordering::Relaxed);
        if seq > last + 1 {
            add(&self.jxs_windows_unread, seq - last - 1);
        }
        add(&self.jxs_windows, 1);
        self.jxs_window_mono_ms
            .store(self.mono_ms(), Ordering::Relaxed);
        self.jxs_window_frames.store(w.frames, Ordering::Relaxed);
        *self.jxs_quality.lock().unwrap_or_else(|e| e.into_inner()) = Some(w.quality());
        add(&self.jxs_frames, w.frames);
        add(&self.jxs_slices, w.slices);
        add(&self.jxs_bytes, w.bytes);
        add(&self.jxs_dropped_busy, w.dropped_busy);
        add(&self.jxs_send_errors, w.send_errors);
        add(&self.jxs_encode_errors, w.encode_errors);
        add(&self.jxs_slot_fills, w.slot_fills);
        add(&self.jxs_fec_sent, w.fec_sent);
        add(&self.jxs_fec_repaired, w.fec_repaired);
        self.jxs_bpp.store(u64::from(w.bpp), Ordering::Relaxed);
        self.jxs_pace_mbps
            .store(u64::from(w.pace_mbps), Ordering::Relaxed);
        if let Some(us) = w.latency_us() {
            self.jxs_latency_us.store(us, Ordering::Relaxed);
        }
        // issue 1543: the jumbo facts are cumulative since the link opened -- the newest value
        let j = &w.jumbo;
        self.jxs_datagram
            .store(j.size.bytes() as u64, Ordering::Relaxed);
        self.jxs_jumbo_state
            .store(jumbo_state_code(j), Ordering::Relaxed);
        self.jxs_jumbo_ups.store(j.counts.ups, Ordering::Relaxed);
        self.jxs_jumbo_downs
            .store(j.counts.downs, Ordering::Relaxed);
        self.jxs_jumbo_down_last.store(
            j.counts.last_down.map_or(NONE, jumbo_down_code),
            Ordering::Relaxed,
        );
        self.jxs_probes_sent
            .store(j.counts.probes_sent, Ordering::Relaxed);
        self.jxs_probes_answered
            .store(j.counts.probes_answered, Ordering::Relaxed);
    }

    /// One poll of the JPEG XS link while it is up: the link counts as connected from now, and a
    /// window not yet read (vstack `take_window`: `(sequence, window)`) is folded in.
    pub fn note_jxs_poll(&self, window: Option<(u64, crate::jxs_link::SendWindow)>) {
        self.note_jxs_connected(now_unix_ms());
        if let Some((seq, w)) = window {
            self.note_jxs_window(seq, &JxsWindow::from_send_window(&w));
        }
    }

    /// vstack#126: the JPEG XS link was replaced. Everything counted per link starts anew (its
    /// `counters_since` moves with the connect), so the new receiver never shows the old one's
    /// figures; the node's own total of dropped frames goes on.
    pub fn note_jxs_link_changed(&self) {
        add(
            &self.jxs_dropped_before,
            self.jxs_dropped_busy.swap(0, Ordering::Relaxed),
        );
        for total in [
            &self.jxs_frames,
            &self.jxs_slices,
            &self.jxs_bytes,
            &self.jxs_send_errors,
            &self.jxs_encode_errors,
            &self.jxs_slot_fills,
            &self.jxs_fec_sent,
            &self.jxs_fec_repaired,
            &self.jxs_windows,
            &self.jxs_windows_unread,
            &self.jxs_last_seq,
            &self.jxs_jumbo_ups,
            &self.jxs_jumbo_downs,
            &self.jxs_probes_sent,
            &self.jxs_probes_answered,
        ] {
            total.store(0, Ordering::Relaxed);
        }
        for newest in [
            &self.jxs_connected_at_ms,
            &self.jxs_bpp,
            &self.jxs_pace_mbps,
            &self.jxs_latency_us,
            &self.jxs_datagram,
            &self.jxs_jumbo_state,
            &self.jxs_jumbo_down_last,
            &self.jxs_window_mono_ms,
            &self.jxs_window_frames,
        ] {
            newest.store(NONE, Ordering::Relaxed);
        }
        *self.jxs_quality.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.jxs_since_mono_ms
            .store(self.mono_ms(), Ordering::Relaxed);
    }

    /// vstack#134: the capture side starts: the status' grace counts from here.
    pub fn note_capture_started(&self) {
        let now = self.mono_ms();
        self.capture_since_mono_ms.store(now, Ordering::Relaxed);
        self.jxs_since_mono_ms.store(now, Ordering::Relaxed);
    }

    /// vstack#134: the capture side is gone. What described it (format, newest windows, link,
    /// preview, frame tap) goes; the totals stay, so a reader's deltas never step back.
    pub fn note_capture_stopped(&self) {
        let device = [
            &self.capture_dropped,
            &self.capture_corrupted,
            &self.capture_gap_pictures,
        ];
        for (before, now) in self.device_before.iter().zip(device) {
            add(before, now.swap(0, Ordering::Relaxed));
        }
        for newest in [
            &self.capture_width,
            &self.capture_height,
            &self.capture_fps_milli,
            &self.window_fps_milli,
            &self.window_luma_p99,
            &self.window_at_ms,
            &self.window_mono_ms,
            &self.window_captured,
            &self.window_sent,
        ] {
            newest.store(NONE, Ordering::Relaxed);
        }
        self.camera_rate_wrong.store(false, Ordering::Relaxed);
        self.source_rate_ppm_milli
            .store(PPM_NONE, Ordering::Relaxed);
        if let Some(tap) = self
            .frame_tap
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            *tap = FrameTapWindow {
                frames: tap.frames,
                refused: tap.refused,
                ..FrameTapWindow::default()
            };
        }
        self.display.note_stopped();
        self.note_jxs_link_changed();
    }

    /// The current totals.
    pub fn snapshot(&self) -> CounterSnapshot {
        // in a `let`: as part of the literal below the lock would be held until its end, and the
        // capture thread takes it at each window
        let frame_tap = *self.frame_tap.lock().unwrap_or_else(|e| e.into_inner());
        let [dropped_before, corrupted_before, gaps_before] = &self.device_before;
        CounterSnapshot {
            // not counters: the reader of the status adds them
            ndi_off: false,
            ndi_library: Default::default(),
            monitor_library: Default::default(),
            display: self.display.snapshot(std::time::Instant::now()),
            frame_tap,
            capture_frames: get(&self.capture_frames),
            capture_lost: get(&self.capture_lost),
            capture_dropped: get(dropped_before) + get(&self.capture_dropped),
            capture_corrupted: get(corrupted_before) + get(&self.capture_corrupted),
            capture_since_mono_ms: get(&self.capture_since_mono_ms),
            emit_frames: get(&self.emit_frames),
            ndi_duplicated: get(&self.ndi_duplicated),
            ndi_skipped: get(&self.ndi_skipped),
            ndi_dropped_busy: get(&self.ndi_dropped_busy),
            ndi_sent: get(&self.ndi_sent),
            jxs_connected_at_ms: opt(&self.jxs_connected_at_ms),
            jxs_since_mono_ms: get(&self.jxs_since_mono_ms),
            jxs_dropped_before: get(&self.jxs_dropped_before),
            jxs_frames: get(&self.jxs_frames),
            jxs_slices: get(&self.jxs_slices),
            jxs_bytes: get(&self.jxs_bytes),
            jxs_dropped_busy: get(&self.jxs_dropped_busy),
            jxs_send_errors: get(&self.jxs_send_errors),
            jxs_encode_errors: get(&self.jxs_encode_errors),
            jxs_slot_fills: get(&self.jxs_slot_fills),
            jxs_fec_sent: get(&self.jxs_fec_sent),
            jxs_fec_repaired: get(&self.jxs_fec_repaired),
            jxs_windows: get(&self.jxs_windows),
            jxs_windows_unread: get(&self.jxs_windows_unread),
            jxs_bpp: opt(&self.jxs_bpp),
            jxs_pace_mbps: opt(&self.jxs_pace_mbps),
            jxs_latency_us: opt(&self.jxs_latency_us),
            jxs_datagram: opt(&self.jxs_datagram),
            jxs_jumbo_state: word(&self.jxs_jumbo_state, &JUMBO_STATES),
            jxs_jumbo_ups: get(&self.jxs_jumbo_ups),
            jxs_jumbo_downs: get(&self.jxs_jumbo_downs),
            jxs_jumbo_down_last: word(&self.jxs_jumbo_down_last, &JUMBO_DOWN_REASONS),
            jxs_probes_sent: get(&self.jxs_probes_sent),
            jxs_probes_answered: get(&self.jxs_probes_answered),
            capture_width: opt(&self.capture_width),
            capture_height: opt(&self.capture_height),
            capture_fps_milli: opt(&self.capture_fps_milli),
            window_fps_milli: opt(&self.window_fps_milli),
            window_luma_p99: opt(&self.window_luma_p99),
            camera_rate_wrong: self.camera_rate_wrong.load(Ordering::Relaxed),
            window_at_ms: opt(&self.window_at_ms),
            now_mono_ms: self.mono_ms(),
            window_mono_ms: opt(&self.window_mono_ms),
            window_captured: opt(&self.window_captured),
            window_sent: opt(&self.window_sent),
            jxs_window_mono_ms: opt(&self.jxs_window_mono_ms),
            jxs_window_frames: opt(&self.jxs_window_frames),
            jxs_quality: *self.jxs_quality.lock().unwrap_or_else(|e| e.into_inner()),
            capture_gap_pictures: get(gaps_before) + get(&self.capture_gap_pictures),
            source_rate_ppm_milli: Some(self.source_rate_ppm_milli.load(Ordering::Relaxed))
                .filter(|m| *m != PPM_NONE),
        }
    }
}

/// A plain copy of [`CamboxVideoCounters`] at one read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CounterSnapshot {
    /// vstack#173: the config wants no NDI output.
    pub ndi_off: bool,
    /// vstack#154: the library that sends the camera's NDI, `None` = nothing sends, and why it cannot be
    /// used ([`crate::ndi_library_choice`]).
    pub ndi_library: (Option<Library>, Option<String>),
    /// The same for the picture that the operator's monitor receives.
    pub monitor_library: (Option<Library>, Option<String>),
    /// vstack#106: the cameraman HDMI preview at this read.
    pub display: crate::display_status::DisplaySnapshot,
    /// vstack#114: the frame tap: its run totals, and the state and copy time of the newest window.
    pub frame_tap: Option<FrameTapWindow>,
    pub capture_frames: u64,
    pub capture_lost: u64,
    pub capture_dropped: u64,
    /// vstack#134: when the capture side last started, ms on the counters' clock.
    pub capture_since_mono_ms: u64,
    pub capture_corrupted: u64,
    pub emit_frames: u64,
    pub ndi_duplicated: u64,
    pub ndi_skipped: u64,
    /// vstack#97: NDI frames not sent because the send had not finished the previous one.
    pub ndi_dropped_busy: u64,
    /// vstack#97: NDI frames sent (by the `ndi-send` thread, or where they were emitted).
    pub ndi_sent: u64,
    pub jxs_connected_at_ms: Option<u64>,
    /// vstack#126: when the running link was started, ms on the counters' clock.
    pub jxs_since_mono_ms: u64,
    /// Frames the links before this one dropped busy.
    pub jxs_dropped_before: u64,
    pub jxs_frames: u64,
    pub jxs_slices: u64,
    pub jxs_bytes: u64,
    pub jxs_dropped_busy: u64,
    pub jxs_send_errors: u64,
    pub jxs_encode_errors: u64,
    pub jxs_slot_fills: u64,
    pub jxs_fec_sent: u64,
    pub jxs_fec_repaired: u64,
    pub jxs_windows: u64,
    pub jxs_windows_unread: u64,
    pub jxs_bpp: Option<u64>,
    pub jxs_pace_mbps: Option<u64>,
    pub jxs_latency_us: Option<u64>,
    /// Issue 1543: the datagram size in force at the newest window (`None` before one).
    pub jxs_datagram: Option<u64>,
    /// [`JUMBO_STATES`] word at the newest window (`None` before one).
    pub jxs_jumbo_state: Option<&'static str>,
    pub jxs_jumbo_ups: u64,
    pub jxs_jumbo_downs: u64,
    /// [`JUMBO_DOWN_REASONS`] word of the newest fallback (`None` = never fell back).
    pub jxs_jumbo_down_last: Option<&'static str>,
    pub jxs_probes_sent: u64,
    pub jxs_probes_answered: u64,
    /// Issue 1592: the negotiated capture size (`None` before the open was noted).
    pub capture_width: Option<u64>,
    pub capture_height: Option<u64>,
    /// The negotiated capture rate in thousandths of a frame per second.
    pub capture_fps_milli: Option<u64>,
    /// The newest report window's captured rate in thousandths (`None` before a window).
    pub window_fps_milli: Option<u64>,
    /// The newest report window's luma p99 (`None` before a window or a luma sample).
    pub window_luma_p99: Option<u64>,
    /// vstack#190: for a minute the camera's pictures have come at a rate the rig cannot use.
    pub camera_rate_wrong: bool,
    /// When the newest report window ended, unix milliseconds.
    pub window_at_ms: Option<u64>,
    /// vstack#91: when this snapshot was read, ms on the counters' monotonic clock (0 = when the
    /// counters were made, before the capture loop).
    pub now_mono_ms: u64,
    /// When the newest capture window ended, on the same clock.
    pub window_mono_ms: Option<u64>,
    /// The newest capture window's captured and NDI-sent frames (`window_sent` is `None` too when the
    /// NDI output was off in it).
    pub window_captured: Option<u64>,
    pub window_sent: Option<u64>,
    /// When the newest JPEG XS window was folded in, on the same clock, and its frames.
    pub jxs_window_mono_ms: Option<u64>,
    pub jxs_window_frames: Option<u64>,
    /// vstack#98: the newest JPEG XS window's link quality (`None` before a window).
    pub jxs_quality: Option<JxsQuality>,
    /// vstack#93: pictures missing in the capture timestamps beyond the sequence gaps
    /// (`av_capture::picture_gaps`, cumulative).
    pub capture_gap_pictures: u64,
    /// The source's frame rate against the emit grid, thousandths of a ppm (`None` before the fit
    /// spans its minute).
    pub source_rate_ppm_milli: Option<i64>,
}

/// What a node is: fixed for the process lifetime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeMeta {
    /// The node name in the discovery list (the lower-case hostname, `cam2`).
    pub node: String,
    /// The NDI source name this box sends (`CAM2 (usb)`).
    pub ndi_name: String,
    /// The JPEG XS link's target (`host:port`), `None` = the link is off.
    pub jxs_target: Option<String>,
    /// vstack#98: the receiving machine's rig name (e.g. `strih-snv`), the status link's `to`: dcontroller's map matches `to` by name, never by
    /// address. `None` = not set.
    pub jxs_target_name: Option<String>,
    /// When the capture loop started (the counters' origin), unix milliseconds.
    pub run_start_unix_ms: u64,
    /// `<boot id>:<process start ticks>` ([`run_id`]), `None` when unreadable.
    pub run_id: Option<String>,
    /// The camera-box version with its build (`X.Y.Z+g<commit>`, issue 1593).
    pub version: String,
}

impl NodeMeta {
    /// This node now: the lower-case hostname, its NDI name, the run id from `/proc`. The JPEG XS
    /// target is the config's (vstack#126), set at each read.
    pub fn of_this_box(hostname: &str, ndi_name: &str) -> Self {
        Self {
            node: hostname.to_lowercase(),
            ndi_name: ndi_name.to_string(),
            jxs_target: None,
            jxs_target_name: None,
            run_start_unix_ms: now_unix_ms(),
            run_id: read_run_id(),
            version: crate::build_id::VERSION.to_string(),
        }
    }
}

/// Whether a once-a-second poll is due; `last` moves to `now` when it is.
pub fn poll_due(last: &mut std::time::Instant, now: std::time::Instant) -> bool {
    if now.duration_since(*last) >= std::time::Duration::from_secs(1) {
        *last = now;
        true
    } else {
        false
    }
}

/// `<boot id>:<process start ticks>` from `/proc/sys/kernel/random/boot_id` and
/// `/proc/self/stat` (field 22, `starttime`), the same run identity the strih browser keeper and
/// the OBS handle facet use. `None` when either is malformed.
pub fn run_id(boot_id: &str, proc_self_stat: &str) -> Option<String> {
    let boot = boot_id.trim();
    if boot.is_empty() {
        return None;
    }
    // the command name (field 2) may hold spaces and parentheses: fields after the LAST ')'
    // start at field 3 (state), so starttime (22) is the 20th of them
    let rest = &proc_self_stat[proc_self_stat.rfind(')')? + 1..];
    let start: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
    Some(format!("{boot}:{start}"))
}

/// Unix seconds as RFC 3339 UTC (`2026-11-20T09:30:05Z`), the contract's timestamp form.
pub fn rfc3339_utc(unix_s: u64) -> String {
    let days = (unix_s / 86_400) as i64;
    let secs = unix_s % 86_400;
    // civil-from-days (H. Hinnant), days since 1970-01-01
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// The wall clock, unix milliseconds (0 before 1970, never a panic).
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// This process's [`run_id`] read from `/proc` (`None` off Linux or when unreadable).
pub fn read_run_id() -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    run_id(&boot, &stat)
}

fn ts(unix_ms: u64) -> String {
    rfc3339_utc(unix_ms / 1000)
}

/// The schema-1 document for one read at `read_at_unix_ms`.
pub fn render_json(meta: &NodeMeta, s: &CounterSnapshot, read_at_unix_ms: u64) -> Value {
    let run_start = ts(meta.run_start_unix_ms);
    let mut connections = Vec::new();
    if !s.ndi_off {
        connections.push(json!({
            "id": format!("ndi:{}->{}", meta.node, meta.ndi_name),
            "source": meta.node,
            "sink": Value::Null,
            "sink_input": Value::Null,
            "stream_name": meta.ndi_name,
            "kind": "ndi",
            "direction": "out",
            "latency_ms": Value::Null,
            "frames_sent": s.ndi_sent,
            "frames_duplicated": s.ndi_duplicated,
            "frames_skipped": s.ndi_skipped,
            "frames_dropped_busy": s.ndi_dropped_busy,
            "counters_since": run_start,
        }));
    }
    if let Some(target) = &meta.jxs_target {
        connections.push(json!({
            "id": format!("jxs:{}->{}", meta.node, target),
            "source": meta.node,
            "sink": target,
            "sink_input": Value::Null,
            "stream_name": Value::Null,
            "kind": "jxs",
            "direction": "out",
            "connected": s.jxs_connected_at_ms.is_some(),
            "latency_ms": s.jxs_latency_us.map(|us| us as f64 / 1000.0),
            "frames_sent": s.jxs_frames,
            "frames_dropped_busy": s.jxs_dropped_busy,
            "slices_sent": s.jxs_slices,
            "bytes_sent": s.jxs_bytes,
            "send_errors": s.jxs_send_errors,
            "encode_errors": s.jxs_encode_errors,
            "slot_fills": s.jxs_slot_fills,
            "fec_sent": s.jxs_fec_sent,
            "fec_repaired": s.jxs_fec_repaired,
            "bpp": s.jxs_bpp,
            "pace_mbps": s.jxs_pace_mbps,
            "windows": s.jxs_windows,
            "windows_unread": s.jxs_windows_unread,
            "datagram": s.jxs_datagram,
            "jumbo_state": s.jxs_jumbo_state,
            "jumbo_ups": s.jxs_jumbo_ups,
            "jumbo_downs": s.jxs_jumbo_downs,
            "jumbo_down_last": s.jxs_jumbo_down_last,
            "probes_sent": s.jxs_probes_sent,
            "probes_answered": s.jxs_probes_answered,
            "counters_since": s.jxs_connected_at_ms.map(ts),
        }));
    }
    // issue 1592: the input (additive keys, schema 1)
    let capture_format = match (s.capture_width, s.capture_height) {
        (Some(width), Some(height)) => json!({
            "width": width,
            "height": height,
            "fps": s.capture_fps_milli.map(from_milli),
        }),
        _ => Value::Null,
    };
    let black = s
        .window_luma_p99
        .map(|p| crate::luma_levels::is_black(p.min(u64::from(u8::MAX)) as u8));
    json!({
        "schema": SCHEMA,
        "node": meta.node,
        "kind": "cambox",
        "version": meta.version,
        "read_at": ts(read_at_unix_ms),
        "run_start": run_start,
        "run_id": meta.run_id,
        "counters_since": run_start,
        "capture_frames": s.capture_frames,
        "capture_lost": s.capture_lost,
        "capture_dropped": s.capture_dropped,
        "capture_corrupted": s.capture_corrupted,
        // vstack#93: `capture_lost` is the emit grid's repeats, whatever their cause (a source
        // clock slower than the grid repeats a picture now and then); the pictures really
        // missing at the device are its sequence gaps plus the frames it skipped without one.
        "capture_gap_pictures": s.capture_gap_pictures,
        "capture_lost_pictures": s.capture_dropped.saturating_add(s.capture_gap_pictures),
        "source_rate_ppm": s.source_rate_ppm_milli.map(|m| m as f64 / 1000.0),
        "emit_frames": s.emit_frames,
        "send_dropped_busy": s.jxs_dropped_before.saturating_add(s.jxs_dropped_busy),
        "capture_format": capture_format,
        "capture_fps": s.window_fps_milli.map(from_milli),
        "luma_p99": s.window_luma_p99,
        "black": black,
        "capture_window_at": s.window_at_ms.map(ts),
        // vstack#106: the cameraman screen, for dcontroller's rig readiness (dcontroller#294)
        "display": s.display.to_json(),
        // vstack#114: the local reader's frames, null before the first window
        "frame_tap": s.frame_tap.map(FrameTapWindow::to_json),
        "connections": connections,
    })
}
