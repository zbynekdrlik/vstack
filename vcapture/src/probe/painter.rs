//! Painter thread: draw QR frames to the HDMI output, recording emitted IDs.
//!
//! The painter writes through a [`Presenter`] (chosen at runtime): the DRM/KMS
//! page-flip presenter ([`crate::probe::kms::KmsPresenter`], tear-free + 1:1,
//! vblank-locked, #79) or the fbdev fallback ([`crate::probe::fb::VsyncFb`],
//! single-buffer vsync-gated write, #68).
//!
//! ## Pacing
//!
//! Two pacing regimes, selected by [`Presenter::paces_on_present`]:
//!
//! - **KMS (`paces_on_present() == true`)** — `present()` blocks until the next
//!   HDMI vblank (the page-flip completion event), so the painter advances
//!   exactly one new id per vblank: 60 fps, 1:1, phase-locked to the capture.
//!   The painter does NO sleeping; the hardware vblank is the clock.
//! - **fbdev (`paces_on_present() == false`)** — `present()` returns
//!   immediately, so the painter sleep-paces at `--paint-fps` (the #68 regime).

use crate::probe::clock_ns;
use crate::probe::payload::Payload;
use crate::probe::presenter::{open_presenter, Presenter, PresenterKind};
use crate::probe::qr::render_qr_bgra;
use crate::probe::scene::{Layout, Scene};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// vstack#189: how long after a refusal a graphics card that another program holds is asked for
/// again. Well below the wedge watchdog's limit, which runs during the wait too.
const CARD_ASK_AGAIN: Duration = Duration::from_secs(1);
const _: () =
    assert!(CARD_ASK_AGAIN.as_secs() * 2 < crate::painter_wedge::PAINTER_WEDGE_THRESHOLD_S as u64);

/// #68: the strictly-next wall-clock frame boundary at or after `now_ns`, for a
/// frame period of `period_ns`. Pure pacing math (mirrors vstack:av/ndi/src/ndi.rs's genlock
/// `next_boundary_100ns`): the painter must advance ids on the SAME absolute
/// wall-clock boundaries the genlock decimator samples on, or the two equal-rate
/// cadences drift out of phase and the decimator skips painted ids (~13% measured
/// on the live cam2 rig at 30 fps paint into 60→30 decimation), which the
/// endpoint-sequence check then reports as spurious "missing" generator ids.
///
/// "Strictly next" (so an exact boundary advances one period) keeps the painter
/// from emitting two ids at the same instant. `period_ns == 0` (fps 0) is guarded
/// — returns `now_ns` (zero wait) rather than dividing by zero.
///
/// Only used in the fbdev (sleep-paced) regime; the KMS presenter paces on the
/// vblank flip and never calls this.
pub fn next_wall_boundary_ns(now_ns: u64, period_ns: u64) -> u64 {
    if period_ns == 0 {
        return now_ns;
    }
    (now_ns / period_ns + 1) * period_ns
}

/// Absolute wall-clock now in ns since the Unix epoch (the genlock clock domain).
fn wall_now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("wall clock before epoch")
        .as_nanos() as u64
}

pub struct PaintParams {
    pub run_id: u32,
    pub fb_device: String,
    /// DRM card device for the KMS presenter (e.g. `/dev/dri/card1`). Ignored
    /// when the fbdev presenter is selected.
    pub drm_device: String,
    /// Which presenter to use (auto = KMS with fbdev fallback).
    pub presenter: PresenterKind,
    pub paint_fps: f64,
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub qr_size: u32,
    /// #1179: the mode-SELECTION refresh (milli-Hz) handed to `pick_mode` when opening the KMS
    /// presenter. Default `TARGET_REFRESH_MHZ` (60_000) selects exactly today's mode; an override
    /// (e.g. 100_000 for the 2560×1080@100 experiment) selects the higher-refresh mode. It is the
    /// SELECTION target only — `is_phase_lockable` still measures the 1:1 lock against the fixed
    /// 60 fps capture rate, so a non-60 Hz run is honestly reported NOT phase-locked. Ignored by the
    /// fbdev presenter (which paces on `--paint-fps`).
    pub mode_refresh_mhz: u32,
    /// Clock domain stamped into each frame's `gen_ts_ns`. `false` (default) ⇒
    /// the shared monotonic `Instant` — correct for Phase-1 single-box loopback
    /// where painter+reader share one process clock. `true` ⇒ CLOCK_REALTIME
    /// epoch ns — required for the #7 ABSOLUTE end-to-end latency, so the
    /// camera-emitted `gen_ts` and the dev1 endpoint tap's wall-clock `recv_ts`
    /// share the DanteSync-disciplined origin (strih = master). MUST match the
    /// taps' `wall_clock` or the subtraction is meaningless.
    pub wall_clock: bool,
    /// Paint two QRs side by side using the Vernier anti-blur scheme (spec §dual-QR).
    /// When `true`, `run_painter` drives a `refresh_tick` counter and alternates
    /// which half is freshly painted each tick so at least one half is always
    /// settled (sharp) when the camera fires. When `false` (default) the original
    /// single-QR path is used unchanged.
    pub dual_qr: bool,
    /// #367: also paint the fixed colour-reference scale (a row of solid known-sRGB
    /// patches) along the bottom band of the canvas, clear of the dual-QR. Lets the
    /// monitor's colours be checked by eye AND sampled per-patch from the recording
    /// (the #364 colour gate). When `false` the canvas carries only the QR(s).
    pub colour_scale: bool,
    /// #751: also paint the constant-velocity motion sweep (a bright ball sweeping the bottom
    /// band) so judder is visible BY EYE on the monitor / multiview / recording, not only via QR
    /// decode. Fully outside the dual-QR + colour-scale zones. Default: ON in --paint-only mode
    /// (the permanent cam2 painter shows it), OFF otherwise.
    pub motion_sweep: bool,
}

/// Vernier dual-QR ids for refresh counter `tick`. LEFT carries the latest EVEN
/// tick, RIGHT the latest ODD tick, so exactly one region changes per refresh and
/// the two are never freshly-painted on the same refresh — at least one is settled
/// (sharp) when the camera fires (the anti-blur guarantee, spec §dual-QR).
pub fn vernier_ids(tick: u64) -> (u32, u32) {
    let left = tick & !1; // latest even <= tick
    let right = if tick == 0 { 0 } else { (tick - 1) | 1 }.min(tick); // latest odd <= tick
    (left as u32, right as u32)
}

/// #854: per-side "last stamped" `gen_ts_ns` for the dual-QR Vernier, persisted across painter
/// ticks by the caller so the SETTLED side's rendered payload stays byte-identical to the
/// previous tick — only the FRESH side (the one whose `frame_id` just changed, per
/// [`vernier_ids`]) gets a new `gen_ts_ns` baked into its payload this tick. Before this existed,
/// `paint_one_frame` stamped a fresh `gen_ts_ns` into BOTH halves every tick regardless of which
/// side changed, so the settled half's QR pixels silently differed tick-to-tick too — defeating
/// the anti-blur/tear-tolerance guarantee ([`vernier_ids`]'s own doc comment: "the other is
/// settled (sharp)"). The tick's own returned/logged `gen_ts_ns` (the ground truth
/// `recording-verdict` joins on by tick/frame_id) is UNCHANGED by this — it is still the fresh
/// clock read every tick; only the SETTLED side's BAKED payload now correctly reflects when that
/// content was actually last generated instead of claiming "now".
#[derive(Debug, Clone, Copy, Default)]
struct VernierGenTs {
    left: i64,
    right: i64,
}

/// The painted frames of a run, `(frame_id, gen_ts_ns, flip_ts_ns)` each.
pub type Emitted = Arc<Mutex<Vec<(u32, i64, i64)>>>;

/// What the painter keeps from one frame to the next: the dual-QR stamps and the dual-QR picture,
/// redrawn only where it changed (vstack#95).
#[derive(Debug, Default)]
struct PaintState {
    vernier_gen: VernierGenTs,
    scene: Scene,
}

/// Render + present ONE frame and return `(logical_id, gen_ts_ns, flip_ts_ns)`.
///
/// The ORDER is the #194 contract, and is the whole point of this helper being testable:
/// 1. stamp `gen_ts_ns` (frame GENERATION — baked into the QR, a pre-flip stamp),
/// 2. render the QR(s) carrying `gen_ts_ns`,
/// 3. `present()` — for KMS this BLOCKS until the vblank page-flip completes (the frame is
///    on screen); for fbdev it returns immediately,
/// 4. stamp `flip_ts_ns` AFTER `present()` returns (the on-screen instant), on the SAME
///    clock domain as `gen_ts_ns`.
///
/// Because step 4 happens strictly after step 1, `flip_ts_ns >= gen_ts_ns` on the monotonic
/// clock (the Phase-1 / default path, `wall_clock=false`). On the wall-clock path
/// (`wall_clock=true`, CLOCK_REALTIME) an NTP/PTP step backward between the two stamps could
/// momentarily make `flip < gen`; every consumer guards that (the flip-based latency guards
/// `flip > 0`, `painter_internal_gen_to_flip` skips `flip < gen`), so it is never a wrong
/// number. The gap is the painter's own render + vblank-wait time, the
/// test-rig artifact that cam2→cam1 must subtract by referencing `flip_ts_ns` not
/// `gen_ts_ns` (#194). Returning the triple (instead of stamping flip before present) is
/// what keeps the inflation out; a refactor that moved the flip stamp before `present()`
/// would break [`flip_ts_is_stamped_after_present_returns`].
fn paint_one_frame(
    presenter: &mut dyn Presenter,
    params: &PaintParams,
    start: Instant,
    frame_id: u32,
    refresh_tick: u64,
    state: &mut PaintState,
) -> Result<(u32, i64, i64)> {
    let gen_ts_ns = clock_ns(start, params.wall_clock);

    // The logical id is decided + the QR rendered here (pre-flip); the id is what the
    // camera reads from the QR.
    let logical_id = if params.dual_qr {
        let vernier_gen = &mut state.vernier_gen;
        // Vernier anti-blur: LEFT carries the latest EVEN tick, RIGHT the latest ODD
        // tick. Exactly one half changes per refresh — the other is settled (sharp).
        let (l, r) = vernier_ids(refresh_tick);
        let logical_id = l.max(r); // the freshly-painted half's id
                                   // #854: left is fresh exactly on EVEN ticks (vernier_ids' `l == tick` there); right is
                                   // fresh on ODD ticks, PLUS tick 0 (the bootstrap — both sides start fresh together, same
                                   // as vernier_ids(0) == (0, 0)). Only a fresh side's stored gen_ts_ns advances this tick;
                                   // a settled side keeps whatever it was last stamped with, so its payload — and therefore
                                   // its rendered QR pixels — is byte-identical to the previous tick.
        let left_fresh = refresh_tick.is_multiple_of(2);
        let right_fresh = refresh_tick == 0 || !refresh_tick.is_multiple_of(2);
        if left_fresh {
            vernier_gen.left = gen_ts_ns;
        }
        if right_fresh {
            vernier_gen.right = gen_ts_ns;
        }
        let left_payload = Payload {
            run_id: params.run_id,
            frame_id: l,
            gen_ts_ns: vernier_gen.left,
        };
        let right_payload = Payload {
            run_id: params.run_id,
            frame_id: r,
            gen_ts_ns: vernier_gen.right,
        };
        // issue 1196: additionally the aux Vernier tick pair in the bottom burn-free gaps — the
        // vertical tick redundancy the projection-tap tear detector needs (a horizontal scanout
        // seam between the bands then yields a clean generation in EACH band). Same even/odd
        // discipline (frame_ids l/r), reserved AUX_TICK_RUN_ID, gen_ts_ns = 0 (constant) — so
        // exactly like the primary pair at most ONE aux mark's pixels change per refresh, and the
        // settled one is byte-identical with no extra state.
        let aux = |frame_id| Payload {
            run_id: crate::probe::recording_latency::AUX_TICK_RUN_ID,
            frame_id,
            gen_ts_ns: 0,
        };
        // #367/#364: the colour-reference scale (a VERTICAL column in the central gap BETWEEN the
        // two dual-QR halves — where the camera reliably captures it), derived from the SAME
        // qr_size/top_margin, so painter and gate agree. #751: the motion sweep LAST, over the
        // blank bottom band, its position a pure function of `refresh_tick`.
        let layout = Layout {
            canvas_w: params.canvas_w,
            canvas_h: params.canvas_h,
            qr_size: params.qr_size,
            colour_scale: params.colour_scale,
            motion_sweep: params.motion_sweep,
        };
        let marks = [left_payload, right_payload, aux(l), aux(r)];
        let (bgra, damage) = state.scene.draw(layout, marks, refresh_tick);
        // For KMS this blocks until the vblank flip completes — that block IS the 1:1 pacing
        // (one new id per HDMI vblank). For fbdev it returns at once.
        presenter.present_damaged(bgra, damage)?;
        logical_id
    } else {
        let payload = Payload {
            run_id: params.run_id,
            frame_id,
            gen_ts_ns,
        };
        let (w, h, qr) = (params.canvas_w, params.canvas_h, params.qr_size);
        let mut bgra = render_qr_bgra(&payload, w, h, qr);
        if params.colour_scale {
            let top = crate::probe::qr::TOP_MARGIN_PX;
            crate::probe::qr::blit_colour_scale_bgra(&mut bgra, w, h, qr, top);
        }
        if params.motion_sweep {
            crate::probe::qr::blit_motion_sweep_bgra(&mut bgra, w, h, refresh_tick);
        }
        presenter.present(&bgra)?;
        frame_id
    };

    // #194: present() has returned ⇒ the frame is now ON SCREEN (the page-flip completed for
    // KMS). Stamp the flip-complete instant on the SAME clock domain as gen_ts so cam2→cam1 =
    // cam1_capture − flip_ts is the true display→capture latency, not the inflated capture −
    // gen (which includes the painter's own render + vblank-wait time).
    let flip_ts_ns = clock_ns(start, params.wall_clock);
    Ok((logical_id, gen_ts_ns, flip_ts_ns))
}

/// Wait `pause` for a graphics card that another program holds (vstack#189): the wedge watchdog
/// hears that this is no wedge. Returns whether the run goes on: no `stop`, no `shutdown` signal.
fn wait_for_card(
    heartbeat: &AtomicU64,
    start: Instant,
    pause: Duration,
    stop: &AtomicBool,
    shutdown: impl Fn() -> bool,
) -> bool {
    let alive = || heartbeat.store(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
    alive();
    std::thread::sleep(pause);
    alive();
    crate::shutdown::painter_should_continue(stop.load(Ordering::Relaxed), shutdown())
}

/// Paint until `stop` is set; returns how many frames were painted. With `emitted`, records
/// `(frame_id, gen_ts_ns, flip_ts_ns)` of every one: 24 bytes a frame, ~124 MB a day, so only a
/// run that reads the list passes it (vstack#95; the permanent painter unit runs for months).
///
/// `gen_ts_ns` is stamped at frame GENERATION (the top of the iteration) — it is the
/// value baked into the QR, which is necessarily a pre-flip stamp (the QR is rendered
/// before the page-flip). `flip_ts_ns` is captured AFTER `present()` returns — for the
/// vblank-locked KMS presenter that return IS the page-flip-complete event, i.e. the
/// instant the frame is ACTUALLY ON SCREEN (#194). The cam2→cam1 optical latency must
/// reference `flip_ts_ns` (real display→capture), NOT `gen_ts_ns`, or it is inflated by
/// the painter's own generate→render→wait-for-vblank time (~16-30ms @ 60Hz). For the
/// fbdev presenter `present()` returns immediately, so `flip_ts_ns` is the post-write
/// instant; it is still >= `gen_ts_ns` (time only moves forward).
///
/// `heartbeat` is #936's painter-wedge watchdog progress marker (see
/// `crate::painter_wedge`'s module doc): stamped with the monotonic elapsed-since-`start` ns
/// immediately after every successful `paint_one_frame()` call and in the wait for a card that
/// another program holds, unconditional on `dual_qr`/`audio_marker` — a SEPARATE watchdog thread
/// (spawned by the caller, `probe::run`) polls it and forces the process to exit loudly the moment
/// it goes stale, because a genuine DRM/KMS kernel hang can leave this whole thread parked in an
/// uninterruptible wait that no signal can preempt.
pub fn run_painter(
    params: PaintParams,
    start: Instant,
    stop: Arc<AtomicBool>,
    emitted: Option<Emitted>,
    current_id: Option<Arc<AtomicU32>>,
    refresh_out: Option<Arc<AtomicU64>>,
    heartbeat: Arc<AtomicU64>,
) -> Result<u64> {
    // #289 — keep the QR painter OFF the isolated capture core (onto the general
    // cores 0-2) so on the painter box (.62) generation can never steal from the
    // capture core. The non-capture cores are derived from /sys (never hardcoded).
    crate::affinity::pin_off_capture_core("painter");
    // Issue 1387: a missed vsync slows the 60 Hz marker index, so nothing SCHED_OTHER may delay it.
    crate::painter_priority::raise_paint_thread_fifo();

    let Some(mut presenter) = open_presenter(
        params.presenter,
        &params.fb_device,
        &params.drm_device,
        params.canvas_w,
        params.canvas_h,
        params.mode_refresh_mhz,
        &mut || {
            let shutdown = crate::shutdown::is_shutdown_requested;
            wait_for_card(&heartbeat, start, CARD_ASK_AGAIN, &stop, shutdown)
        },
    )?
    else {
        tracing::info!("painter: the run ended before the graphics card was free, nothing painted");
        return Ok(0);
    };
    // #936 review follow-up: seed the heartbeat the INSTANT open_presenter() succeeds, before the
    // paint loop even starts. open_presenter() (device open, acquire_master_lock, connector/mode
    // enumeration, the two make_slot() dumb-buffer allocations, the initial set_crtc) has NO inner
    // timeout of its own and can legitimately take longer than PAINTER_WEDGE_THRESHOLD_S (a cold
    // boot's connector/EDID probing, or the GPU/DRM subsystem still settling right after a PREVIOUS
    // wedge-triggered restart) -- without this seed the watchdog's clock starts at `start` (process
    // spawn) and would blame that legitimate open latency on the paint loop, potentially exiting
    // before the painter ever paints its first frame and turning one recoverable wedge into a
    // self-sustaining crash loop on cam2-painter.service's Restart=always/RestartSec=2. This
    // matches the #945 capture_wedge precedent's ACTUAL behavior (VideoCapture::open_with_controls
    // runs to completion on the main thread BEFORE that watchdog thread is even spawned, so device-
    // open cost is never charged against ITS threshold either) -- the loop below then updates this
    // same heartbeat every frame, so from here on the threshold measures only PER-FRAME stalls.
    heartbeat.store(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
    let flip_paced = presenter.paces_on_present();
    if flip_paced {
        if presenter.phase_locked() {
            tracing::info!(
                "painter: vblank-locked DRM page-flip — tear-free 1:1 at 60Hz (--paint-fps ignored)"
            );
        } else {
            tracing::warn!(
                "painter: presenter paces on vblank flip but mode is NOT 60Hz — \
                 NOT a true 1:1 phase-locked run (--paint-fps ignored)"
            );
        }
    }
    let mut frame_id: u32 = 0;

    // #68: pace on absolute WALL-CLOCK frame boundaries in the multi-node path
    // (`wall_clock` true — the genlock-decimated camera path) so the painter ticks
    // at the SAME phase as the genlock decimator (vstack:av/ndi/src/ndi.rs wall-boundary pacing).
    // A monotonic-paced 30 fps painter into a 60→30 wall-clock decimator drifts out
    // of phase and ~13% of ids are never sampled into NDI (measured live). For the
    // Phase-1 single-box loopback (`wall_clock` false) the painter+reader share one
    // monotonic process clock, so monotonic pacing is correct there — keep it.
    //
    // Both regimes apply ONLY when the presenter does not pace itself (fbdev). The
    // KMS presenter blocks on the vblank flip in present(), which IS the pacing.
    let period_ns: u64 = (1_000_000_000f64 / params.paint_fps).round() as u64;
    // Monotonic-pacing state (used only when !wall_clock && !flip_paced).
    let period = Duration::from_secs_f64(1.0 / params.paint_fps);
    let mut next = Instant::now();

    // Dual-QR Vernier: counts refreshes so vernier_ids can assign stable left/right ids.
    let mut refresh_tick: u64 = 0;
    // #854: per-side last-stamped gen_ts_ns, persisted across ticks — see VernierGenTs; and the
    // picture itself (vstack#95).
    let mut state = PaintState::default();

    // #1186: break the paint loop on a graceful shutdown signal (SIGTERM/SIGINT/SIGHUP, e.g.
    // `systemctl stop cam2-painter.service`) as well as the local `stop` flag. Breaking cleanly
    // returns from run_painter, which drops `presenter` -> KmsPresenter::Drop runs the #660
    // blank_fbdev, leaving /dev/fb0 a deterministic black frame instead of the last painted frame
    // frozen on cam2's HDMI monitor (SIGTERM's default disposition would otherwise skip Drop). The
    // decision is the Tier-0-tested `shutdown::painter_should_continue` so the shipped logic is the
    // tested logic.
    while crate::shutdown::painter_should_continue(
        stop.load(Ordering::Relaxed),
        crate::shutdown::is_shutdown_requested(),
    ) {
        let (logical_id, gen_ts_ns, flip_ts_ns) = paint_one_frame(
            presenter.as_mut(),
            &params,
            start,
            frame_id,
            refresh_tick,
            &mut state,
        )?;
        // #936: progress proof for the painter-wedge watchdog — stamped the INSTANT
        // paint_one_frame() (render + present()) returns, unconditional on mode, mirroring
        // #945's "immediately after process_frame() returns" placement.
        heartbeat.store(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if let Some(ref e) = emitted {
            e.lock().unwrap().push((logical_id, gen_ts_ns, flip_ts_ns));
        }
        refresh_tick = refresh_tick.wrapping_add(1);
        if let Some(ref c) = current_id {
            c.store(logical_id, Ordering::Relaxed);
        }
        if let Some(ref r) = refresh_out {
            r.store(refresh_tick, Ordering::Relaxed);
        }

        if !params.dual_qr {
            frame_id = frame_id.wrapping_add(1);
        }

        if flip_paced {
            // The vblank flip in present() already paced this iteration — no sleep.
            continue;
        }

        if params.wall_clock {
            // Sleep to the next absolute wall-clock boundary (decimator-phase-locked).
            let now = wall_now_ns();
            let target = next_wall_boundary_ns(now, period_ns);
            std::thread::sleep(Duration::from_nanos(target - now));
        } else {
            next += period;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else {
                next = now;
            }
        }
    }
    tracing::info!("painter: emitted {refresh_tick} frames");
    Ok(refresh_tick)
}

#[cfg(test)]
mod tests {
    use super::{paint_one_frame, vernier_ids, wait_for_card, PaintParams, PaintState};
    use crate::probe::presenter::{Presenter, PresenterKind};
    use anyhow::Result;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    /// vstack#189: the watchdog ends the program after 3 s without a sign of life.
    #[test]
    fn the_wait_for_a_card_is_no_wedge_and_ends_with_the_run() {
        let (heartbeat, stop) = (AtomicU64::new(0), AtomicBool::new(false));
        let (start, pause) = (Instant::now(), Duration::from_millis(20));
        let goes_on = |shutdown| wait_for_card(&heartbeat, start, pause, &stop, || shutdown);
        assert!(goes_on(false));
        assert!(heartbeat.load(Ordering::Relaxed) >= pause.as_nanos() as u64);
        assert!(!goes_on(true), "a TERM");
        stop.store(true, Ordering::Relaxed);
        assert!(!goes_on(false), "the run's end");
    }

    /// A fake presenter whose `present()` SLEEPS — modelling the KMS vblank-wait. The frame
    /// is "on screen" only when present() returns, so a correctly-ordered painter stamps
    /// flip_ts strictly AFTER that sleep. The sleep makes the gen→flip gap large + reliably
    /// measurable, so the test FAILS if flip_ts were ever stamped before present() returns
    /// (the #194 inflation bug).
    struct SleepyPresenter {
        present_sleep: Duration,
    }
    impl Presenter for SleepyPresenter {
        fn dimensions(&self) -> (u32, u32) {
            (64, 64)
        }
        fn present(&mut self, _bgra: &[u8]) -> Result<()> {
            std::thread::sleep(self.present_sleep);
            Ok(())
        }
        fn paces_on_present(&self) -> bool {
            true
        }
    }

    fn test_params() -> PaintParams {
        PaintParams {
            run_id: 7,
            fb_device: String::new(),
            drm_device: String::new(),
            presenter: PresenterKind::Fbdev,
            paint_fps: 60.0,
            canvas_w: 64,
            canvas_h: 64,
            qr_size: 32,
            mode_refresh_mhz: crate::probe::kms::TARGET_REFRESH_MHZ,
            wall_clock: false,
            dual_qr: false,
            colour_scale: false,
            motion_sweep: false,
        }
    }

    #[test]
    fn flip_ts_is_stamped_after_present_returns() {
        // #194 CONTRACT TEST (not a tautology): drive the real per-frame helper with a
        // presenter that BLOCKS ~10ms in present(). gen_ts is stamped before render; flip_ts
        // after present() returns. So flip_ts − gen_ts MUST be at least the present() sleep —
        // proving flip is stamped on the on-screen side of the flip, not before it. A
        // refactor that moved the flip stamp before present() would yield ~0 gap and FAIL.
        let mut p = SleepyPresenter {
            present_sleep: Duration::from_millis(10),
        };
        let params = test_params();
        let start = Instant::now();
        let (id, gen_ts, flip_ts) =
            paint_one_frame(&mut p, &params, start, 0, 0, &mut PaintState::default()).unwrap();
        assert_eq!(id, 0, "single-QR logical id is the frame_id");
        assert!(flip_ts >= gen_ts, "flip_ts >= gen_ts always");
        let gap_ms = (flip_ts - gen_ts) as f64 / 1_000_000.0;
        assert!(
            gap_ms >= 9.0,
            "flip_ts must be stamped AFTER the ~10ms present() block (gap was {gap_ms:.2}ms) — \
             a flip stamped before present() would re-inflate cam2→cam1 (#194)"
        );
    }

    #[test]
    fn flip_ts_ge_gen_ts_with_instant_present_too() {
        // With a non-blocking present() (the fbdev regime) flip_ts is still >= gen_ts (time
        // only moves forward) — the contract holds regardless of presenter pacing. dual_qr
        // path here, to cover the Vernier logical-id branch in the same helper.
        let mut p = SleepyPresenter {
            present_sleep: Duration::ZERO,
        };
        let mut params = test_params();
        params.dual_qr = true;
        let start = Instant::now();
        let (id, gen_ts, flip_ts) =
            paint_one_frame(&mut p, &params, start, 0, 4, &mut PaintState::default()).unwrap();
        // refresh_tick 4 ⇒ vernier_ids(4) = (4, 3) ⇒ logical_id = max = 4.
        assert_eq!(
            id, 4,
            "dual-QR logical id is the freshly-painted (max) half"
        );
        assert!(
            flip_ts >= gen_ts,
            "flip_ts >= gen_ts on instant present too"
        );
    }

    /// A presenter that stores the last frame it was given, so a test can decode what was
    /// actually rendered (paint_one_frame itself only returns the (id, gen_ts, flip_ts) tuple,
    /// not the pixels).
    struct CapturingPresenter {
        dims: (u32, u32),
        last: Option<Vec<u8>>,
    }
    impl Presenter for CapturingPresenter {
        fn dimensions(&self) -> (u32, u32) {
            self.dims
        }
        fn present(&mut self, bgra: &[u8]) -> Result<()> {
            self.last = Some(bgra.to_vec());
            Ok(())
        }
        fn paces_on_present(&self) -> bool {
            false
        }
    }

    // issue 1196: selects by (run_id, frame_id) — since the aux tick pair landed, a frame_id is
    // no longer unique per canvas (the aux marks deliberately duplicate the primary pair's
    // frame_ids under AUX_TICK_RUN_ID), so a frame_id-only find would nondeterministically
    // return either mark.
    fn decode_payload(
        bgra: &[u8],
        w: u32,
        h: u32,
        run_id: u32,
        frame_id: u32,
    ) -> crate::probe::payload::Payload {
        let luma = crate::probe::luma::bgra_to_luma(bgra, w, h, w * 4);
        // #1280: decode through the MAXIMALLY robust path (plain full-frame ∪ #202 bottom-band
        // upscaled tiles ∪ #754 top-band optical crop), NOT the bare plain pass. The synthetic
        // canvas carries FOUR crisp QRs (two 700px primary halves + the two 210px co-located aux
        // marks, issue 1270); rqrr's greedy full-frame `detect_grids` intermittently drops exactly
        // one of them for an unlucky per-run primary mask, which flaked
        // `settled_left_half_payload_is_byte_identical_across_the_next_tick` on CI
        // ("run_id 7 frame_id 2 not found"). The robust path recovers a dropped primary from the
        // top-band crop and a dropped aux from its upscaled bottom-band tile. This is decode
        // COVERAGE only — a given `(run_id, frame_id)` always decodes the SAME `gen_ts_ns`, so
        // every byte-identity assertion below is unchanged.
        crate::probe::qr::decode_qr_luma_all_robust_optical(luma)
            .into_iter()
            .find(|p| p.run_id == run_id && p.frame_id == frame_id)
            .unwrap_or_else(|| {
                panic!("run_id {run_id} frame_id {frame_id} not found in decoded payloads")
            })
    }

    /// #854 RED: the dual-QR Vernier anti-blur/tear-tolerance guarantee ("the settled half is
    /// byte-identical to the previous tick, so a capture straddling the refresh boundary reads
    /// the same bits regardless of which side of the seam it lands on") does NOT hold today —
    /// `paint_one_frame` stamps a FRESH gen_ts_ns into BOTH halves' payloads every tick,
    /// regardless of which side's frame_id actually changed. Real-rig evidence (#854): a capture
    /// straddling exactly one 60Hz refresh shows ~50% data-module bit errors on whichever side
    /// it reads mid-transition — consistent with the settled side's payload (and therefore its
    /// QR pixels) silently changing every tick.
    ///
    /// tick 2 -> vernier_ids(2) = (2, 1): LEFT just became fresh (id 2).
    /// tick 3 -> vernier_ids(3) = (2, 3): LEFT is now SETTLED (still id 2); RIGHT is fresh (id 3).
    /// The LEFT payload decoded from each tick's rendered canvas must be byte-identical.
    #[test]
    fn settled_left_half_payload_is_byte_identical_across_the_next_tick() {
        let (w, h, qr) = (1920u32, 1080u32, 700u32);
        let mut p = CapturingPresenter {
            dims: (w, h),
            last: None,
        };
        let mut params = test_params();
        params.dual_qr = true;
        params.canvas_w = w;
        params.canvas_h = h;
        params.qr_size = qr;
        let start = Instant::now();
        let mut state = PaintState::default();

        let (_, gen2, _) = paint_one_frame(&mut p, &params, start, 0, 2, &mut state).unwrap();
        let bgra2 = p.last.clone().unwrap();
        std::thread::sleep(Duration::from_micros(1));
        let (_, gen3, _) = paint_one_frame(&mut p, &params, start, 0, 3, &mut state).unwrap();
        let bgra3 = p.last.clone().unwrap();

        let left2 = decode_payload(&bgra2, w, h, params.run_id, 2);
        let left3 = decode_payload(&bgra3, w, h, params.run_id, 2);
        let right3 = decode_payload(&bgra3, w, h, params.run_id, 3);

        assert_eq!(
            left2.gen_ts_ns, gen2,
            "the fresh side's payload carries the tick's own gen_ts_ns"
        );
        assert_eq!(
            right3.gen_ts_ns, gen3,
            "the fresh side's payload carries the tick's own gen_ts_ns"
        );
        assert_ne!(
            gen2, gen3,
            "two distinct ticks must stamp two distinct clock reads"
        );
        assert_eq!(
            left3, left2,
            "#854: the SETTLED left half's payload (frame_id AND gen_ts_ns) must be byte-\
             identical across the tick where only the right half changes — a capture straddling \
             this refresh boundary must read the same bits either side of the seam"
        );

        // issue 1196: the SAME settled-byte-identity property extends to the aux tick pair —
        // the settled aux-left mark (even tick 2) decodes identically across the tick where only
        // the right side changes, and its gen_ts_ns is the constant 0 by design.
        let aux = crate::probe::recording_latency::AUX_TICK_RUN_ID;
        let aux_left2 = decode_payload(&bgra2, w, h, aux, 2);
        let aux_left3 = decode_payload(&bgra3, w, h, aux, 2);
        let aux_right3 = decode_payload(&bgra3, w, h, aux, 3);
        assert_eq!(
            aux_left3, aux_left2,
            "issue 1196: the SETTLED aux-left mark must be byte-identical across the tick"
        );
        assert_eq!(
            aux_left2.gen_ts_ns, 0,
            "aux marks carry a constant gen_ts of 0"
        );
        assert_eq!(aux_right3.gen_ts_ns, 0);
    }

    /// issue 1196 — the aux Vernier tick pair round-trips through the shared `decode_payload`
    /// helper alongside the primary dual-QR at the rig geometry: all four marks decode, the aux
    /// pair carries the reserved run_id + the primary pair's own even/odd frame_ids + a constant
    /// `gen_ts_ns = 0`. (The helper decodes through the robust `decode_qr_luma_all_robust_optical`
    /// — a strict superset of the production `decode_qr_luma_all` — since #1280; a crisp 4-code
    /// canvas is the one decode with no other recovery. The wire format + geometry + decoder reach
    /// the round-trip proves are unchanged by that.) This is the painter-level render→decode
    /// round-trip the decode-fixture rule requires for a pattern change; the REAL-captured-frame
    /// fixture is mined from the first rig run after the painter redeploy (a promotion
    /// precondition — `.claude/rules/projection-tap-tear-detect.md`).
    #[test]
    fn aux_tick_pair_round_trips_alongside_the_dual_qr_1196() {
        let (w, h, qr) = (1920u32, 1080u32, 700u32);
        let mut p = CapturingPresenter {
            dims: (w, h),
            last: None,
        };
        let mut params = test_params();
        params.dual_qr = true;
        params.canvas_w = w;
        params.canvas_h = h;
        params.qr_size = qr;
        let start = Instant::now();
        let mut state = PaintState::default();
        // tick 4 → vernier_ids(4) = (4, 3): primary left fresh (4), right settled (3); the aux
        // pair mirrors the same ids under AUX_TICK_RUN_ID.
        let (_, gen, _) = paint_one_frame(&mut p, &params, start, 0, 4, &mut state).unwrap();
        let bgra = p.last.clone().unwrap();

        let aux = crate::probe::recording_latency::AUX_TICK_RUN_ID;
        let pl = decode_payload(&bgra, w, h, params.run_id, 4);
        let pr = decode_payload(&bgra, w, h, params.run_id, 3);
        let al = decode_payload(&bgra, w, h, aux, 4);
        let ar = decode_payload(&bgra, w, h, aux, 3);
        assert_eq!(
            pl.gen_ts_ns, gen,
            "primary fresh half carries this tick's gen_ts"
        );
        assert_eq!(pr.run_id, params.run_id);
        assert_eq!(al.gen_ts_ns, 0, "aux marks bake a constant gen_ts of 0");
        assert_eq!(ar.gen_ts_ns, 0);
        // And the blit target is the pure module's proven layout (the painter passes the same
        // qr_size/top_margin, so the rendered marks sit inside the machine-proven rectangles).
        // issue 1270: both marks are co-located in the RIGHT burn-free gap [1120, 1578), clear of
        // imag's BottomCenterLeft burn [382, 684) that occluded the old LEFT slot on the CAM2 leg.
        let rects = crate::aux_tick::aux_tick_rects(w, h, qr, crate::probe::qr::TOP_MARGIN_PX)
            .expect("rig aux layout fits");
        assert_eq!(rects[0].y, 745, "left (even) aux at the design y");
        assert_eq!(rects[1].y, 745, "right (odd) aux at the design y");
        // The exact x pins prove the painter (probe path) blits at the pure module's co-located
        // geometry — both marks in the RIGHT gap, fully right of imag's BCL burn's right edge (684)
        // so there is no occlusion on the CAM2 projection leg. (The pure-module geometry itself is
        // pinned in src/aux_tick.rs::canonical_rects_are_the_design_values / …clear_the_imag_burn…)
        assert_eq!(
            rects[0].x, 1137,
            "left (even) aux co-located in the RIGHT gap (issue 1270)"
        );
        assert_eq!(
            rects[1].x, 1351,
            "right (odd) aux co-located in the RIGHT gap (issue 1270)"
        );
    }

    /// #1179: the dual-QR must still encode→render→decode cleanly at the 2560×1080 override canvas
    /// with the proportionally-scaled QR (700 → 933). The half positions are `canvas_w/2`-relative
    /// in `render_qr_dual_bgra`, so they auto-scale; only `qr_size` changes. Decoded through the
    /// test's `decode_payload` helper (the robust `decode_qr_luma_all_robust_optical`, a strict
    /// superset of the production `decode_qr_luma_all` the recording verdict uses; #1280) — a
    /// real-captured-frame fixture is deferred to adoption time.
    #[test]
    fn dual_qr_round_trips_at_the_scaled_2560_canvas_geometry_1179() {
        let (w, h) = (2560u32, 1080u32);
        let qr =
            crate::painter_mode::scaled_qr_size(700, crate::painter_mode::BASELINE_CANVAS_W, w);
        assert_eq!(qr, 933, "scaled QR px for a 2560-wide canvas");
        let mut p = CapturingPresenter {
            dims: (w, h),
            last: None,
        };
        let mut params = test_params();
        params.dual_qr = true;
        params.canvas_w = w;
        params.canvas_h = h;
        params.qr_size = qr;
        let start = Instant::now();
        let mut state = PaintState::default();
        // tick 4 → vernier_ids(4) = (4, 3): left=4 (fresh), right=3 (settled). Both halves must
        // decode to their own payloads from the scaled-geometry render.
        let (logical_id, gen, _) =
            paint_one_frame(&mut p, &params, start, 0, 4, &mut state).unwrap();
        assert_eq!(
            logical_id, 4,
            "dual-QR logical id is the freshly-painted (max) half"
        );
        let bgra = p.last.clone().unwrap();
        assert_eq!(
            bgra.len(),
            (w * h * 4) as usize,
            "canvas is the full 2560×1080 BGRA frame"
        );

        let left = decode_payload(&bgra, w, h, params.run_id, 4);
        let right = decode_payload(&bgra, w, h, params.run_id, 3);
        assert_eq!(left.run_id, params.run_id);
        assert_eq!(left.frame_id, 4);
        assert_eq!(
            left.gen_ts_ns, gen,
            "the fresh left half carries this tick's gen_ts_ns"
        );
        assert_eq!(right.run_id, params.run_id);
        assert_eq!(right.frame_id, 3);
    }

    #[test]
    fn vernier_ids_interleave_even_left_odd_right() {
        assert_eq!(vernier_ids(0), (0, 0)); // tick 0: left fresh=0, no odd yet -> right 0
        assert_eq!(vernier_ids(1), (0, 1)); // right updates to 1
        assert_eq!(vernier_ids(2), (2, 1)); // left updates to 2
        assert_eq!(vernier_ids(3), (2, 3)); // right updates to 3
        assert_eq!(vernier_ids(4), (4, 3));
        // The fresh side equals the tick; the other is the previous parity -> the two
        // are never both freshly-changed on the same tick (the anti-blur guarantee).
        for t in 1..1000u64 {
            let (l, r) = vernier_ids(t);
            let fresh_is_left = t % 2 == 0;
            if fresh_is_left {
                assert_eq!(l as u64, t);
            } else {
                assert_eq!(r as u64, t);
            }
        }
    }
}
