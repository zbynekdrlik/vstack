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
//!
//! vstack#151: while a file asks for them, quiet high tones sound under all of it ([`Pilot`]; how to
//! ask is in `crate::pilot_tones`).
#![cfg(target_os = "linux")]

use crate::pilot_tones::{
    event_row, samples_in, Edge, Request, RequestFile, ToneControl, Tones, EVENTS_HEADER,
};
use crate::qpsk_marker::{
    marker_signal, qpsk_marker_log_header, qpsk_marker_log_row, to_stereo_i16, AudioParams,
};
use alsa::pcm::{Access, Format, HwParams, State, TstampType, PCM};
use alsa::{Direction, ValueOr};
use anyhow::{Context, Result};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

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
        pilot_request: PathBuf,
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
            let pilot = Pilot::new(pilot_request, &params, start, wall_clock);
            if let Err(e) = run_emit(
                &pcm,
                pilot,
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
    pcm: &PCM,
    mut pilot: Pilot,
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
        pcm,
        io: pcm.io_i16()?,
    };
    let sr = params.sample_rate as i64;
    // Pre-render all 256 marker signals once (stereo i16). The emit loop just picks one — no
    // per-marker float work on the audio thread.
    let markers: Vec<Vec<i16>> = (0..=255u8)
        .map(|i| to_stereo_i16(&marker_signal(i, params), params.amplitude))
        .collect();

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
            pilot.play(&card, &markers[index as usize])?;
        } else {
            // Keep the stream alive & self-paced (blocking write) — never let the ring drain.
            pilot.play(&card, &SILENCE)?;
        }
    }
    pilot.finish(&card)
}

/// The pilot tones (vstack#151) as they go to the sound card: asked for by a file, mixed into every
/// block, and each thing that happened written into the events file beside it.
struct Pilot {
    request: PathBuf,
    events: PathBuf,
    control: ToneControl,
    tones: Tones,
    block: Vec<i16>,
    rate: u32,
    marker: f64,
    start: Instant,
    wall_clock: bool,
    /// The end of the last write that the card took whole.
    fed: Instant,
    /// Since when the card stands still after an underrun.
    still: Option<Instant>,
    underruns: u64,
    /// When the last sample of tones that ended plays: until then the card must not be closed.
    quiet_from: Instant,
    /// Why the request file could not be read, so that it is told once.
    unread: Option<String>,
}

impl Pilot {
    fn new(request: PathBuf, params: &AudioParams, start: Instant, wall_clock: bool) -> Self {
        let mut events = request.clone().into_os_string();
        events.push(".csv");
        let pilot = Self {
            request,
            events: events.into(),
            control: ToneControl::default(),
            tones: Tones::new(params.sample_rate),
            block: Vec::new(),
            rate: params.sample_rate,
            marker: params.amplitude,
            start,
            wall_clock,
            fed: Instant::now(),
            still: None,
            underruns: 0,
            quiet_from: Instant::now(),
            unread: None,
        };
        pilot.tell("start", pilot.now_ns(), 0, "");
        pilot
    }

    fn now_ns(&self) -> i64 {
        crate::probe::clock_ns(self.start, self.wall_clock)
    }

    /// Play a block, with the tones that are asked for now.
    fn play(&mut self, card: &impl Output, block: &[i16]) -> Result<()> {
        let now = self.start.elapsed();
        let (file, unread) = match read_request(&self.request) {
            Ok(file) => (file, None),
            Err(reason) => (None, Some(reason)),
        };
        let looked = self.control.look(file, now, self.rate, self.marker);
        let new_unread = unread.clone().filter(|_| unread != self.unread);
        self.unread = unread;
        match (new_unread, looked) {
            (Some(reason), _) | (None, Err(reason)) => {
                self.tell("refused", self.now_ns(), 0, &reason);
            }
            (None, Ok(Some(asked))) => self.tell("asked", self.now_ns(), 0, &asked),
            (None, Ok(None)) => {}
        }
        let wanted = self.control.wanted(now).cloned();
        self.mix_and_write(card, block, wanted.as_ref())
    }

    /// Let tones that still sound fade out before the painter closes the card.
    fn finish(&mut self, card: &impl Output) -> Result<()> {
        while self.tones.sounding() {
            self.mix_and_write(card, &SILENCE, None)?;
        }
        let still_to_play = self.quiet_from.saturating_duration_since(Instant::now());
        if !still_to_play.is_zero() {
            card.play_out();
        }
        Ok(())
    }

    fn mix_and_write(
        &mut self,
        card: &impl Output,
        block: &[i16],
        wanted: Option<&Request>,
    ) -> Result<()> {
        let rate = i64::from(self.rate);
        let queued_ns = card.queued() * 1_000_000_000 / rate;
        let plays_ns = self.now_ns() + queued_ns;
        self.block.clear();
        self.block.extend_from_slice(block);
        let edges = self.tones.add(&mut self.block, wanted.map(|r| &r.tones));
        match write_all(card, &self.block, &mut self.fed) {
            Ok(None) => {}
            Ok(Some(since)) => {
                self.still.get_or_insert(since);
            }
            Err(e) => {
                let ts_ns = self.now_ns() - self.fed.elapsed().as_nanos() as i64;
                self.tell("lost", ts_ns, 0, &format!("{e:#}"));
                return Err(e);
            }
        }
        for edge in edges {
            let (event, frame) = match edge {
                Edge::On(frame) => ("on", frame),
                Edge::Off(frame) => ("off", frame),
            };
            let ts_ns = plays_ns + frame as i64 * 1_000_000_000 / rate;
            let from_now = u64::try_from(ts_ns - self.now_ns()).unwrap_or(0);
            self.quiet_from = Instant::now() + Duration::from_nanos(from_now);
            self.tell(event, ts_ns, 0, "");
        }
        if let Some(since) = self.still.filter(|_| card.running()) {
            self.still = None;
            self.underruns += 1;
            let stood = since.elapsed();
            let ts_ns = self.now_ns() - stood.as_nanos() as i64;
            let detail = format!("number {} since the start", self.underruns);
            self.tell("underrun", ts_ns, samples_in(stood, self.rate), &detail);
        }
        Ok(())
    }

    /// Best effort, like the marker's log: a full disk must not stop the sound.
    fn tell(&self, event: &str, ts_ns: i64, samples: u64, detail: &str) {
        let row = event_row(event, ts_ns, samples, detail);
        eprintln!("[pilot-tones] {}", row.trim_end());
        if let Err(e) = append_event(&self.events, &row) {
            eprintln!("[pilot-tones] {}: {e}", self.events.display());
        }
    }
}

/// Opened for each row, there are few: a file that somebody cleaned away is made again. It is kept
/// over a restart of the painter, for the restart itself is a hole.
fn append_event(path: &Path, row: &str) -> std::io::Result<()> {
    let mut file = File::options().create(true).append(true).open(path)?;
    if file.metadata()?.len() == 0 {
        file.write_all(EVENTS_HEADER.as_bytes())?;
    }
    file.write_all(row.as_bytes())
}

fn read_request(path: &Path) -> std::result::Result<Option<RequestFile>, String> {
    let read = || {
        let mut file = File::open(path)?;
        let written = file.metadata()?.modified()?;
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        let age = SystemTime::now().duration_since(written);
        Ok::<_, std::io::Error>(RequestFile {
            text,
            written,
            age: age.unwrap_or_default(),
        })
    };
    match read() {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Frames per silence write between markers — one period, so the loop wakes ~every period to check
/// the refresh tick while keeping the ring fed.
const SILENCE_FRAMES: usize = 1024;
/// It keeps the ring fed between markers (continuous feed).
static SILENCE: [i16; SILENCE_FRAMES * 2] = [0; SILENCE_FRAMES * 2];

/// The sound card, as the emit loop needs it.
trait Output {
    /// Blocks until there is room; how many frames of the interleaved stereo it took.
    fn write(&self, stereo: &[i16]) -> alsa::Result<usize>;
    /// Make it ready again after a failed write; how long it had stood still until now, by its own
    /// stamp. That stamp can be the start of the stream instead: when the card hung without an
    /// underrun, and on HDA cards before Linux 6.12.
    fn recover(&self, e: alsa::Error) -> Duration;
    fn running(&self) -> bool;
    /// Frames that play before the next one written.
    fn queued(&self) -> i64;
    /// Wait until all that was written has played.
    fn play_out(&self);
}

struct Card<'a> {
    pcm: &'a PCM,
    io: alsa::pcm::IO<'a, i16>,
}

impl Output for Card<'_> {
    fn write(&self, stereo: &[i16]) -> alsa::Result<usize> {
        self.io.writei(stereo)
    }

    fn recover(&self, e: alsa::Error) -> Duration {
        let status = self.pcm.status();
        let stood = status.map(|s| between(s.get_trigger_htstamp(), s.get_htstamp()));
        self.pcm.recover(e.errno(), true).ok();
        self.pcm.prepare().ok();
        stood.unwrap_or_default()
    }

    fn running(&self) -> bool {
        self.pcm.state() == State::Running
    }

    fn queued(&self) -> i64 {
        self.pcm.delay().unwrap_or(0)
    }

    fn play_out(&self) {
        self.pcm.drain().ok();
    }
}

/// Zero when `to` is not after `from`.
fn between(from: libc::timespec, to: libc::timespec) -> Duration {
    let ns = |t: libc::timespec| i128::from(t.tv_sec) * 1_000_000_000 + i128::from(t.tv_nsec);
    Duration::from_nanos(u64::try_from(ns(to) - ns(from)).unwrap_or(0))
}

/// Blocking interleaved write of the whole stereo buffer, recovering once from an underrun so a
/// transient hiccup never kills the stream. A write that an underrun cut goes on where it stopped.
/// After a failed write: since when the card stood still, never before `fed`, the end of the last
/// write it took whole.
fn write_all(out: &impl Output, stereo: &[i16], fed: &mut Instant) -> Result<Option<Instant>> {
    let mut rest = stereo.as_chunks::<2>().0;
    let mut still = None;
    while !rest.is_empty() {
        match out.write(rest.as_flattened()) {
            Ok(frames) => {
                rest = &rest[frames..];
                if rest.is_empty() {
                    *fed = Instant::now();
                }
            }
            Err(e) if still.is_some() => return Err(e).context("ALSA writei after recover"),
            Err(e) => {
                let stood = out.recover(e);
                let since = Instant::now().checked_sub(stood);
                still = Some(since.map_or(*fed, |since| since.max(*fed)));
            }
        }
    }
    Ok(still)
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
        // the time of an underrun (vstack#151)
        swp.set_tstamp_mode(true)?;
        swp.set_tstamp_type(TstampType::Monotonic).ok();
        pcm.sw_params(&swp)?;
    }
    Ok(pcm)
}

#[cfg(test)]
#[path = "qpsk_emit_tests.rs"]
mod tests;
