//! Probe+Linux glue (#188): a dedicated thread that emits the QR-based (QPSK) A/V-sync audio marker
//! on the cam2 HDMI audio out (`hw:CARD=PCH,DEV=3`) alongside the painted dual-QR, logging
//! `(index, frame_id, emit_playout_ts_ns)` per marker. OFF the capture core.
//!
//! CONTINUOUS FEED — the reason this replaces `audio_marker_io` (the chirp): a bursty
//! write-then-idle emitter lets the ALSA ring DRAIN between markers, the PCM STOPS, and the next
//! write XRUN-freezes (observed on HDMI after the first chirp). Here the thread ALWAYS writes —
//! silence between markers, the marker samples when one is due — so the stream never underruns. The
//! encode is the pure norihiro-compatible QPSK from `crate::qpsk_marker`.
//!
//! #431: that same continuous-feed design means ALSA `state: RUNNING` (the `#420`
//! `scripts/lib/audio-marker-check.sh` self-check) is satisfied by the silence carrier ALONE, even
//! if this loop's `tick >= last_fired + cadence` condition never fires (a stalled painter refresh
//! tick, or broken `current_id`/`refresh` wiring) — RUNNING-but-silent is not audible. So this
//! module also writes each emitted marker's CSV row to an optional `marker_log_path` file
//! INCREMENTALLY, as it fires (not just via `QpskEmitter::join()`'s full log on shutdown), so an
//! external poller can observe actual emission mid-run — the hardened check's whole mechanism.
#![cfg(target_os = "linux")]

use crate::qpsk_marker::{
    marker_signal, qpsk_marker_log_header, qpsk_marker_log_row, to_stereo_i16, AudioParams,
};
use alsa::pcm::{Access, Format, HwParams, PCM};
use alsa::{Direction, ValueOr};
use anyhow::{Context, Result};
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

/// One logged marker: the QPSK `index` carried in the audio, the dual-QR `frame_id` displayed when
/// it played out, and the playout wall/proc timestamp (ns). recording-verdict pairs a decoded audio
/// index → this `frame_id` → the video time of that frame → the A/V offset.
pub type QpskMarkerLog = Vec<(u8, u32, i64)>;

pub struct QpskEmitter {
    handle: JoinHandle<()>,
    log: Arc<Mutex<QpskMarkerLog>>,
    /// #936: `Some(reason)` the instant `run_emit` returns `Err` (the loop's `while
    /// !stop.load(...)` condition means an early return can ONLY happen via the `?` on a write
    /// failure — a clean shutdown always returns `Ok(())` after `stop` becomes true). `None` while
    /// still running OR after a clean stop-triggered exit. The caller's control loop
    /// (`probe::run::run_paint_only`) polls [`Self::death_reason`] to fail the WHOLE run loudly
    /// the instant the marker dies, instead of silently completing the full duration on a
    /// truncated marker log (script-failure-policy).
    died: Arc<Mutex<Option<String>>>,
}

impl QpskEmitter {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        device: String,
        params: AudioParams,
        current_id: Arc<AtomicU32>,
        refresh: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
        start: Instant,
        wall_clock: bool,
        cadence_ticks: u64,
        marker_log_path: Option<PathBuf>,
    ) -> Result<QpskEmitter> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let log_thread = log.clone();
        let died = Arc::new(Mutex::new(None));
        let died_thread = died.clone();
        // Open before the thread so a bad device fails the run loudly (not silently in a thread).
        let pcm = open_playback(&device, params.sample_rate)?;
        // #431: create/truncate the incremental marker-log file (header only) NOW, synchronously,
        // before the emit thread starts — so a self-check polling this path the instant the
        // emitter is up sees a real (if still header-only) file rather than racing its creation on
        // the first marker. A failure to create it fails the run loudly, same as a bad ALSA device
        // above (never silently skip the hardening this file exists for).
        let log_file = match &marker_log_path {
            Some(p) => {
                let mut f = File::create(p)
                    .with_context(|| format!("create incremental marker log {}", p.display()))?;
                f.write_all(qpsk_marker_log_header(&params).as_bytes())
                    .with_context(|| format!("write marker log header {}", p.display()))?;
                Some(f)
            }
            None => None,
        };
        let handle = std::thread::spawn(move || {
            crate::affinity::pin_off_capture_core("qpsk-marker");
            if let Err(e) = run_emit(
                pcm,
                &params,
                &current_id,
                &refresh,
                &stop,
                start,
                wall_clock,
                cadence_ticks,
                &log_thread,
                log_file,
            ) {
                let msg = format!("{e:#}");
                eprintln!("[qpsk-marker] emit thread error: {msg}");
                // #936: record the death reason where the caller's control loop can see it — the
                // eprintln! above alone never reached run_paint_only, which is exactly how three
                // independent live sessions died silently mid-run while the painter kept painting.
                *died_thread.lock().unwrap() = Some(msg);
            }
        });
        Ok(QpskEmitter { handle, log, died })
    }

    /// #936: `Some(reason)` iff the emit loop died before an external `stop` request (an
    /// unrecoverable ALSA write failure) — `None` while still alive or after a clean
    /// stop-triggered exit. Poll this from the caller's control loop to catch a silent marker
    /// death mid-run instead of only finding out at the final `join()`.
    pub fn death_reason(&self) -> Option<String> {
        self.died.lock().unwrap().clone()
    }

    pub fn join(self) -> QpskMarkerLog {
        let _ = self.handle.join();
        Arc::try_unwrap(self.log)
            .map(|m| m.into_inner().unwrap())
            .unwrap_or_default()
    }
}

#[allow(clippy::too_many_arguments)]
fn run_emit(
    pcm: PCM,
    params: &AudioParams,
    current_id: &AtomicU32,
    refresh: &AtomicU64,
    stop: &AtomicBool,
    start: Instant,
    wall_clock: bool,
    cadence_ticks: u64,
    log: &Mutex<QpskMarkerLog>,
    mut log_file: Option<File>,
) -> Result<()> {
    let card = Card {
        pcm: &pcm,
        io: pcm.io_i16()?,
    };
    let sr = params.sample_rate as i64;
    // Pre-render all 256 marker signals once (stereo i16). The emit loop just picks one — no
    // per-marker float work on the audio thread.
    let markers: Vec<Vec<i16>> = (0..=255u8)
        .map(|i| to_stereo_i16(&marker_signal(i, params), params.amplitude))
        .collect();
    // One period of silence keeps the ring fed between markers (continuous feed).
    let silence = vec![0i16; SILENCE_FRAMES * 2];

    let mut last_fired: u64 = 0;
    let cadence = cadence_ticks.max(1);
    while !stop.load(Ordering::Relaxed) {
        let tick = refresh.load(Ordering::Relaxed);
        // Fire once the painter has advanced a full cadence past the last marker (and is running).
        if tick >= last_fired + cadence && tick > 0 {
            last_fired = tick;
            // Playout time = now + the frames still queued ahead of ours (ALSA delay) → the real
            // DAC instant this marker sounds, not the enqueue instant. The continuous feed keeps
            // the ring NEARLY FULL (~150–170 ms at the 8192-frame ring), so the frame_id must be
            // compensated the same way: `playout_frame_id` converts the ALSA delay into painter
            // frames (~10 @ 60 fps) so the logged id is the dual-QR actually ON SCREEN when the
            // marker is heard. Logging the raw enqueue-instant id biased the measured A/V offset
            // by the whole ring delay (the −194.5 ms live number carried ~160 ms of it).
            let delay_frames = pcm.delay().unwrap_or(0);
            let ts = crate::probe::clock_ns(start, wall_clock) + delay_frames * 1_000_000_000 / sr;
            let fid = crate::qpsk_marker::playout_frame_id(
                current_id.load(Ordering::Relaxed),
                delay_frames,
                params.sample_rate,
                params.vr_num,
                params.vr_den,
            );
            // #398: the index IS `fid`'s low byte (not an independent free-running counter) so a
            // LIVE receiver (the OBS dock) can pair audio→video with NO side channel — it just
            // looks up "which recent frame had this low byte". The offline emit-log CSV pairing
            // (`av_offset_candidates`) is index-derivation-agnostic (groups by whatever value is
            // logged), so this is a no-op change for the already-calibrated recording-verdict path.
            let index = crate::qpsk_marker::frame_id_to_index(fid);
            log.lock().unwrap().push((index, fid, ts));
            // #431: append+flush this row NOW (best-effort — a log-write hiccup must never break
            // audio emission, the primary job of this thread) so an external poller sees the row
            // count grow within one cadence of this marker actually firing.
            if let Some(f) = log_file.as_mut() {
                let row = qpsk_marker_log_row(index, fid, ts);
                if let Err(e) = f.write_all(row.as_bytes()) {
                    eprintln!("[qpsk-marker] incremental marker log write failed: {e:#}");
                } else if let Err(e) = f.flush() {
                    eprintln!("[qpsk-marker] incremental marker log flush failed: {e:#}");
                }
            }
            write_all(&card, &markers[index as usize])?;
        } else {
            // Keep the stream alive & self-paced (blocking write) — never let the ring drain.
            write_all(&card, &silence)?;
        }
    }
    Ok(())
}

/// Frames per silence write between markers — one period, so the loop wakes ~every period to check
/// the refresh tick while keeping the ring fed.
const SILENCE_FRAMES: usize = 1024;

/// The sound card, as the emit loop needs it.
trait Output {
    /// Blocks until there is room; how many frames of the interleaved stereo it took.
    fn write(&self, stereo: &[i16]) -> alsa::Result<usize>;
    /// Make it ready again after a failed write.
    fn recover(&self, e: alsa::Error);
}

struct Card<'a> {
    pcm: &'a PCM,
    io: alsa::pcm::IO<'a, i16>,
}

impl Output for Card<'_> {
    fn write(&self, stereo: &[i16]) -> alsa::Result<usize> {
        self.io.writei(stereo)
    }

    fn recover(&self, e: alsa::Error) {
        self.pcm.recover(e.errno(), true).ok();
        self.pcm.prepare().ok();
    }
}

/// Blocking interleaved write of the whole stereo buffer, recovering once from an underrun so a
/// transient hiccup never kills the stream. A write that an underrun cut goes on where it stopped.
fn write_all(out: &impl Output, stereo: &[i16]) -> Result<()> {
    let mut rest = stereo;
    let mut recovered = false;
    while !rest.is_empty() {
        match out.write(rest) {
            Ok(frames) => rest = &rest[frames * 2..],
            Err(e) if recovered => return Err(e).context("ALSA writei after recover"),
            Err(e) => {
                recovered = true;
                out.recover(e);
            }
        }
    }
    Ok(())
}

fn open_playback(device: &str, sample_rate: u32) -> Result<PCM> {
    let pcm = PCM::new(device, Direction::Playback, false)
        .with_context(|| format!("open ALSA playback {device}"))?;
    let buffer_frames: i64 = 8192;
    let period: i64 = 1024;
    {
        let hwp = HwParams::any(&pcm)?;
        hwp.set_channels(2)?;
        hwp.set_rate(sample_rate, ValueOr::Nearest)?;
        hwp.set_format(Format::s16())?;
        hwp.set_access(Access::RWInterleaved)?;
        hwp.set_period_size(period, ValueOr::Nearest)?;
        hwp.set_buffer_size_near(buffer_frames)?;
        pcm.hw_params(&hwp)?;
    }
    {
        let swp = pcm.sw_params_current()?;
        // Start once ~half the ring is queued, so the continuous silence feed starts smoothly and
        // stays fed (no start/stop between markers — that was the chirp XRUN).
        swp.set_start_threshold(period * 2)?;
        swp.set_avail_min(period)?;
        pcm.sw_params(&swp)?;
    }
    Ok(pcm)
}

#[cfg(test)]
#[path = "qpsk_emit_tests.rs"]
mod tests;
