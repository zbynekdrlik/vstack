//! #1303 + issue 1367 — the pure receiver-side AUDIO ↔ video-FIFO pairing decision for a
//! genlocked NDI source.
//!
//! ## What the video does, and what the audio must do
//!
//! A `genlock_fifo` source releases each frame once its NDI stamp is due against the wall clock
//! (`vendor/obs-studio/libobs/obs-source.c`). The frame a tick presents reaches the program at
//! `stamp + (tick − presented stamp)`, its age at the render tick. That age is the source's REAL
//! stamp→present delay. On a canvas-rate source the presented frame is the queue head; on a source
//! at N ≥ 2 × the canvas rate it is the NEWEST matured frame, so the head would over-read by
//! (N − 1) source intervals. The delay is `latency_ms` only on a source whose FIFO is exactly one
//! pin deep. A shallow cg feed sits 2–3 frames deep at a 3 ms pin, which makes its delay 60–100 ms
//! (the win-resolume `ts_head_skew_ms=97` at `latency_ms=3`).
//!
//! #1303 held the audio by the fixed `latency_ms` on its ARRIVAL clock. Audio therefore led video by
//! `delay − latency_ms − arrival lag`, about 94 ms on resolume, and `audio_pairing_offset_ms` was
//! computed against the same `latency_ms` and read 0.
//!
//! Issue 1367 (Option 3) makes the audio follow the video's MEASURED delay:
//!
//! 1. **Measure.** Every ts-align tick that PRESENTS a frame samples
//!    `tick_scheduled_wall − presented_stamp` ([`video_delay_sample_ns`]; the scheduled instant, so
//!    a late tick's processing lag is not counted). A tick off the per-second grid (a wall-clock
//!    step slewing back) is not sampled. [`video_delay_track`] smooths it with an EMA
//!    ([`VIDEO_DELAY_EMA_SHIFT`]).
//! 2. **Quantize with hysteresis.** A change of the smoothed delay by half a frame or more
//!    ([`video_delay_moved`]) ARMS a re-application. The new whole-ms delay
//!    ([`video_delay_round_ms`]) is applied once the EMA has settled ([`VIDEO_DELAY_SETTLE_TICKS`]).
//!    Applying at the crossing itself would latch the audio half-way through a one-frame step, and
//!    the half-frame hysteresis would never correct it afterwards.
//! 3. **Place.** The audio ingest ([`audio_hold_mode`] / [`audio_place_term_ns`]) places a packet
//!    with timecode `tc` (the same wall-epoch basis DistroAV stamps the video with) at the OBS
//!    monotonic instant `tc + off_live + delay`. `off_live = mono_now − wall_now` is read on EVERY
//!    packet that needs it ([`audio_wall_to_mono_ns`], [`audio_needs_live_offset`]), never latched,
//!    because the wall and QPC clocks drift apart (318 ms on resolume). Packets that follow append
//!    back to back. The genlock ASRC rate servo (disciplined against the wall clock) and its level
//!    loop then hold the captured depth, so the drift is absorbed physically between placements.
//! 4. **Slew, never step (ROZHODNUTÉ 5827497952).** A shallow N==1 source's audio follows its
//!    LATCHED per-lock video depth ([`video_delay_lock_ms`]), so its hold is constant between
//!    relocks. A change of the hold while audio PLAYS (a relock with a new depth, the late
//!    latency→timecode switch) is SLEWED ([`audio_hold_action`] → [`AudioHoldAction::Slew`]): the
//!    packets keep appending back to back and the ASRC resampler stretches or compresses at
//!    [`AUDIO_SLEW_PPM`] until the term delta is paid ([`audio_slew_step_ns`]), the level target
//!    moving with each step. The old immediate re-placement was the audible dropout the songplayer
//!    gate measured. A first placement and a timeline discontinuity still PLACE
//!    ([`audio_level_shift_ns`]); a source with no ASRC resampler keeps the legacy step.
//! 5. **Observe.** `audio_pairing_offset_ms` is the applied audio delay minus the MEASURED video
//!    delay ([`pairing_offset_ms`] with [`video_delay_reference_ns`]). The health verdict flags it
//!    above half a frame ([`decide_audio_health`]). It is a PROXY: it compares the applied hold with
//!    the measured delay and never observes where the audio samples actually sit, so a wrong
//!    placement, or a depth the rate servo walked, would still read 0.
//!
//! Until the first video delay is known, a wall-clock-timecoded source's audio is WITHHELD
//! ([`AudioHoldMode::Pending`]) so its first placement already lands on the right delay, for at
//! most [`AUDIO_WITHHOLD_MAX_NS`]; after that, and for an audio timestamp that is not a wall-clock
//! timecode, the ingest keeps the #1303 behaviour: arrival basis + `latency_ms`
//! ([`AudioHoldMode::Latency`]).
//!
//! This is orthogonal to the ASRC servo (#803/#912/#1084), which disciplines the audio
//! sample-clock RATE (ppm). This module owns the PHASE (where the audio is placed).
//!
//! ## Why crate-root + pure `std`
//!
//! The whole `probe` module is `#[cfg(feature = "probe")]` (pulls image/qr/drm deps that balloon
//! the shared `target/`, per the Local Build Policy). This decision needs none of that, so it
//! lives here as a pure module — the exact `src/genlock_lock_state.rs` / `vstack:rig/core/src/genlock_backlog.rs`
//! pattern: it unit-tests Tier-0 (standalone-rustc,
//! `.claude/rules/vendored-libobs-change-safety.md` §"pure-std crate-root module"), and its C
//! mirror (the contiguous `genlock_audio_*` / `genlock_video_delay_*` `static inline` block in
//! `obs-source.c`) is held byte-identical by the committed parity gate
//! `tests/it/genlock_audio_pairing_parity.rs` (the #1003 lift-and-compile recipe). The two-clock
//! bench proving |A/V| ≤ 5 ms is camera-box's test-only `genlock_audio_pairing_bench.rs`.

/// Nanoseconds per millisecond (the audit line + OBS timestamps are in ns; the operator knob is
/// in ms).
pub const NS_PER_MS: u64 = 1_000_000;

/// The EMA weight of one new stamp→present delay sample, as a right shift: `smoothed += (sample −
/// smoothed) / 2^SHIFT`. 3 = 1/8, a time constant of 8 render ticks (0.27 s at 30 fps). Single
/// held/shed ticks move the EMA by only an eighth of a frame, well inside the half-frame
/// hysteresis. Mirror of `GENLOCK_VIDEO_DELAY_EMA_SHIFT`.
pub const VIDEO_DELAY_EMA_SHIFT: u32 = 3;

/// The render ticks a re-application waits after the half-frame trigger fires before it applies the
/// smoothed delay. 64 ticks = 8 EMA time constants: a one-frame step has converged to
/// `33.3 ms · (7/8)^64 ≈ 6 µs`, so the applied value is the NEW delay, not a mid-step one. 2.1 s at
/// 30 fps, 1.1 s at 60 fps. Mirror of `GENLOCK_VIDEO_DELAY_SETTLE_TICKS`.
pub const VIDEO_DELAY_SETTLE_TICKS: u32 = 64;

/// The per-source audio hold, in nanoseconds, for a hold of `hold_ms`. Used for the #1303
/// latency-mode hold (`hold_ms = latency_ms`) and to express any applied hold in ns.
///
/// Mirror of `genlock_audio_present_delay_ns` in `obs-source.c`.
pub fn genlock_audio_delay_ns(hold_ms: u32) -> u64 {
    hold_ms as u64 * NS_PER_MS
}

/// One stamp→present delay sample: the PRESENTED frame's age at the render tick's SCHEDULED wall
/// instant (`genlock_n1_tick_wall_now`). Clamped to at least 1 ns, so a frame stamped at or after
/// the tick never produces the `0` "unseeded" sentinel of [`video_delay_smooth_ns`] (which would
/// re-seed the EMA on every such tick).
///
/// Mirror of `genlock_video_delay_sample_ns`.
pub fn video_delay_sample_ns(tick_wall_ns: u64, presented_stamp_ns: u64) -> u64 {
    tick_wall_ns.saturating_sub(presented_stamp_ns).max(1)
}

/// One EMA step of the smoothed stamp→present delay. `0` is the unseeded sentinel: the first sample
/// seeds the EMA. The step truncates toward zero, identically in C (`int64_t` division), and every
/// sum wraps like the C `uint64_t` arithmetic (no signed overflow at any input). With samples ≥ 1
/// (the [`video_delay_sample_ns`] clamp) a seeded EMA never returns to 0.
///
/// Mirror of `genlock_video_delay_smooth_ns`.
pub fn video_delay_smooth_ns(smoothed_ns: u64, sample_ns: u64) -> u64 {
    if smoothed_ns == 0 {
        return sample_ns;
    }
    let diff = sample_ns.wrapping_sub(smoothed_ns) as i64;
    smoothed_ns.wrapping_add((diff / (1i64 << VIDEO_DELAY_EMA_SHIFT)) as u64)
}

/// The smoothed delay rounded to whole ms, never 0 (`0` means "no delay applied yet").
///
/// Mirror of `genlock_video_delay_round_ms`.
pub fn video_delay_round_ms(smoothed_ns: u64) -> u32 {
    let ms = smoothed_ns.saturating_add(NS_PER_MS / 2) / NS_PER_MS;
    if ms == 0 {
        1
    } else if ms > u32::MAX as u64 {
        u32::MAX
    } else {
        ms as u32
    }
}

/// Has the smoothed delay moved by HALF A FRAME or more from the applied one (or is nothing applied
/// yet)? `2·|smoothed − applied| ≥ interval`. An unknown interval (0) never counts as a move.
///
/// Mirror of `genlock_video_delay_moved`.
pub fn video_delay_moved(applied_ms: u32, smoothed_ns: u64, interval_ns: u64) -> bool {
    if applied_ms == 0 {
        return true;
    }
    if interval_ns == 0 {
        return false;
    }
    let applied_ns = applied_ms as u64 * NS_PER_MS;
    let diff = smoothed_ns.abs_diff(applied_ns);
    diff.saturating_mul(2) >= interval_ns
}

/// The per-source video-delay tracker state (the three `obs_source` fields
/// `genlock_video_delay_smoothed_ns` / `_applied_ms` / `_settle_ticks`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoDelayTracker {
    /// The EMA of the stamp→present delay, ns (0 = unseeded).
    pub smoothed_ns: u64,
    /// The quantized delay the audio follows, ms (0 = not measured yet → the #1303 latency hold).
    pub applied_ms: u32,
    /// Render ticks left until an armed re-application applies (0 = idle). Under a lock it counts
    /// UP the consecutive ticks the realized delay sat half a frame or more off the applied one.
    pub settle_ticks: u32,
    /// Issue 1367 (design 5830750134) — the lock last applied (0 = the free tracker): a NEW lock
    /// applies at once, the same lock lets the realized delay bound the hold.
    pub locked_ms: u32,
}

/// Issue 1367 (design 5830750134) — under the SAME lock, the render ticks the smoothed realized
/// delay must stay half a frame or more off the applied hold, CONSECUTIVELY, before the hold
/// follows it. Longer than the hold's climb onto a capped latched depth (3 holds × the 30-tick
/// throttle = 90 ticks), so a normal climb onto D never moves the audio; a disturbance's one-frame
/// excursion (≤ one throttle window) resets it. Mirror of `GENLOCK_VIDEO_DELAY_FOLLOW_TICKS`.
pub const VIDEO_DELAY_FOLLOW_TICKS: u32 = 180;

/// Issue 1367 (ROZHODNUTÉ 5827497952) — the `lock_ms` of [`video_delay_track`] while a SHALLOW N==1
/// source measures its first per-lock depth: smooth only, apply nothing, so the audio waits for the
/// latched depth instead of following the floating one. Mirror of `GENLOCK_VIDEO_DELAY_LOCK_PENDING`.
pub const VIDEO_DELAY_LOCK_PENDING: u32 = u32::MAX;

/// Issue 1367 — the `lock_ms` the render thread passes to [`video_delay_track`] for an N==1 source
/// with the shallow per-lock depth state (`genlock_n1_depth::ShallowDepth`): a latched depth D →
/// `round(D · interval)` ms (the audio follows the LOCKED video delay, constant until the next
/// relock); no D yet but a window measuring → [`VIDEO_DELAY_LOCK_PENDING`]; otherwise 0 (the free
/// Option-3 tracker, e.g. an N>=2 source). Mirror of `genlock_video_delay_lock_ms`.
pub fn video_delay_lock_ms(target_frames: u64, measuring: bool, interval_ns: u64) -> u32 {
    if target_frames != 0 && interval_ns != 0 {
        video_delay_round_ms(target_frames.saturating_mul(interval_ns))
            .min(VIDEO_DELAY_LOCK_PENDING - 1)
    } else if measuring {
        VIDEO_DELAY_LOCK_PENDING
    } else {
        0
    }
}

/// One render tick of the tracker: smooth the sample; an idle tracker ARMS a settle countdown when
/// the smoothed delay has moved half a frame or more; an armed one counts down and, at 0, applies
/// the rounded smoothed delay if it is STILL half a frame or more away (a transient that reversed
/// during the settle applies nothing, so the audio is never re-placed for a sub-half-frame change).
///
/// Issue 1367 (ROZHODNUTÉ 5827497952): `lock_ms` ([`video_delay_lock_ms`]) overrides the apply —
/// `0` = the free tracker above; [`VIDEO_DELAY_LOCK_PENDING`] = smooth only, apply nothing; any other
/// value = the LOCKED delay of a shallow source's latched depth.
///
/// Design 5830750134 (the audio never holds beyond the video actually on air): a NEW lock applies
/// at once (a clean latch still places the audio once, straight onto D); under the SAME lock the
/// hold follows the smoothed REALIZED delay once it has stayed half a frame or more off the applied
/// hold for [`VIDEO_DELAY_FOLLOW_TICKS`] consecutive ticks — a latched D the video never reaches
/// (the live 400 ms lock over a 233 ms video) or a clamped D under a slower arrival. A hold climb
/// onto D, or a disturbance's one-frame excursion, is shorter and never moves the audio. Leaving a
/// lock for the free tracker clears the follow count, so it cannot leak into the free countdown.
///
/// Mirror of `genlock_video_delay_track`.
pub fn video_delay_track(
    t: &mut VideoDelayTracker,
    lock_ms: u32,
    sample_ns: u64,
    interval_ns: u64,
) {
    t.smoothed_ns = video_delay_smooth_ns(t.smoothed_ns, sample_ns);
    if lock_ms == VIDEO_DELAY_LOCK_PENDING {
        t.settle_ticks = 0;
        return;
    }
    if lock_ms != 0 {
        if lock_ms != t.locked_ms || t.applied_ms == 0 {
            t.locked_ms = lock_ms;
            t.applied_ms = lock_ms;
            t.settle_ticks = 0;
        } else if video_delay_moved(t.applied_ms, t.smoothed_ns, interval_ns) {
            t.settle_ticks = t.settle_ticks.saturating_add(1);
            if t.settle_ticks >= VIDEO_DELAY_FOLLOW_TICKS {
                t.applied_ms = video_delay_round_ms(t.smoothed_ns);
                t.settle_ticks = 0;
            }
        } else {
            t.settle_ticks = 0;
        }
        return;
    }
    if t.locked_ms != 0 {
        t.locked_ms = 0;
        t.settle_ticks = 0;
    }
    if t.settle_ticks > 0 {
        t.settle_ticks -= 1;
        if t.settle_ticks == 0 && video_delay_moved(t.applied_ms, t.smoothed_ns, interval_ns) {
            t.applied_ms = video_delay_round_ms(t.smoothed_ns);
        }
    } else if video_delay_moved(t.applied_ms, t.smoothed_ns, interval_ns) {
        t.settle_ticks = VIDEO_DELAY_SETTLE_TICKS;
    }
}

/// How a source's audio is held. Discriminants match the C `GENLOCK_AUDIO_HOLD_*` defines.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioHoldMode {
    /// Not a genlock source: no hold.
    Off = 0,
    /// The #1303 hold: arrival basis + `latency_ms` (before the first measurement settles, or for
    /// an audio timestamp that is not a wall-clock timecode).
    Latency = 1,
    /// Issue 1367: timecode → wall → OBS clock through the live offset + the measured video delay.
    Timecode = 2,
    /// Issue 1367 (ROZHODNUTÉ 5827497952): a timecode-capable genlock source whose video delay is
    /// not known yet — its audio is WITHHELD (not placed) so the first placement already lands on
    /// the right delay, at most [`AUDIO_WITHHOLD_MAX_NS`] after its first packet.
    Pending = 3,
}

impl AudioHoldMode {
    /// The integer the C helpers use.
    pub fn code(self) -> u8 {
        self as u8
    }
    /// The audit-line token (`audio_hold=`).
    pub fn token(self) -> &'static str {
        match self {
            AudioHoldMode::Off => "off",
            AudioHoldMode::Latency => "latency",
            AudioHoldMode::Timecode => "timecode",
            AudioHoldMode::Pending => "pending",
        }
    }
    /// Is audio PLAYING under this mode (placed into the mix)? Off plays unheld; Pending plays
    /// nothing.
    pub fn is_active(self) -> bool {
        matches!(self, AudioHoldMode::Latency | AudioHoldMode::Timecode)
    }
}

/// Issue 1367 — how long a timecode-capable genlock source's audio is withheld at most while its
/// video delay is unknown (a box whose ticks never land on the grid never measures one). After it,
/// the #1303 latency hold plays, and a later video delay is SLEWED in. Mirror of
/// `GENLOCK_AUDIO_WITHHOLD_MAX_NS`.
pub const AUDIO_WITHHOLD_MAX_NS: u64 = 10_000_000_000;

/// Issue 1367 — has the withhold window of a source whose first genlock audio packet arrived at
/// `first_packet_ns` (OBS monotonic; 0 = none yet) run out at `now_ns`? Mirror of
/// `genlock_audio_withhold_expired`.
pub fn audio_withhold_expired(first_packet_ns: u64, now_ns: u64) -> bool {
    first_packet_ns != 0 && now_ns.saturating_sub(first_packet_ns) >= AUDIO_WITHHOLD_MAX_NS
}

/// Pick the hold for one audio packet. `latency_ms == 0` is the unreachable floor-violating value
/// (the pin is seeded ≥ 3 ms) and holds nothing, as in #1303. Issue 1367: a wall-clock-timecoded
/// source with no video delay yet is WITHHELD ([`AudioHoldMode::Pending`]) until
/// [`audio_withhold_expired`], then falls back to the latency hold.
///
/// Mirror of `genlock_audio_hold_mode`.
pub fn audio_hold_mode(
    genlock_fifo: bool,
    latency_ms: u32,
    audio_ts_is_wallclock: bool,
    video_delay_ms: u32,
    withhold_expired: bool,
) -> AudioHoldMode {
    if !genlock_fifo || latency_ms == 0 {
        AudioHoldMode::Off
    } else if audio_ts_is_wallclock && video_delay_ms > 0 {
        AudioHoldMode::Timecode
    } else if audio_ts_is_wallclock && !withhold_expired {
        AudioHoldMode::Pending
    } else {
        AudioHoldMode::Latency
    }
}

/// The hold (ms) a mode applies — reported as `audio_delay_ms=`.
///
/// Mirror of `genlock_audio_hold_ms`.
pub fn audio_hold_ms(mode: AudioHoldMode, latency_ms: u32, video_delay_ms: u32) -> u32 {
    match mode {
        AudioHoldMode::Off | AudioHoldMode::Pending => 0,
        AudioHoldMode::Latency => latency_ms,
        AudioHoldMode::Timecode => video_delay_ms,
    }
}

/// Does this packet need the live wall→mono offset? Only when the new or the previous hold is the
/// timecode placement (its term, or the re-placement shift's previous term, contains the offset).
/// Every other audio source (a mic, desktop audio, a latency-mode genlock source) skips the two
/// clock reads.
///
/// Mirror of `genlock_audio_needs_live_offset`.
pub fn audio_needs_live_offset(mode: AudioHoldMode, prev_mode: AudioHoldMode) -> bool {
    mode == AudioHoldMode::Timecode || prev_mode == AudioHoldMode::Timecode
}

/// The live wall→OBS-monotonic offset: `mono_now − wall_now` (two's-complement, so a monotonic
/// clock far below the wall epoch gives the right negative value). Read on every packet.
///
/// Mirror of `genlock_audio_wall_to_mono_ns`.
pub fn audio_wall_to_mono_ns(mono_now_ns: u64, wall_now_ns: u64) -> i64 {
    mono_now_ns.wrapping_sub(wall_now_ns) as i64
}

/// The term added to the audio packet's timestamp AFTER the #1303 ingest's `+ timing_adjust`
/// (and the sync-offset / resample-offset adjusts). `in.timestamp` there is `tc + timing_adjust`,
/// so:
///
/// - `Off` → 0;
/// - `Latency` → `hold`, placing the packet at `arrival + hold` (the #1303 arrival basis);
/// - `Timecode` → `off_live + hold − timing_adjust`, placing the packet at `tc + off_live + hold`:
///   the OBS monotonic instant of the wall instant the same-timecode video frame presents at.
///
/// All arithmetic wraps like the C `uint64_t`/`int64_t` sums.
///
/// Mirror of `genlock_audio_place_term_ns`.
pub fn audio_place_term_ns(
    mode: AudioHoldMode,
    hold_ms: u32,
    off_live_ns: i64,
    timing_adjust_ns: u64,
) -> i64 {
    let hold_ns = genlock_audio_delay_ns(hold_ms) as i64;
    match mode {
        AudioHoldMode::Off | AudioHoldMode::Pending => 0,
        AudioHoldMode::Latency => hold_ns,
        AudioHoldMode::Timecode => off_live_ns
            .wrapping_add(hold_ns)
            .wrapping_sub(timing_adjust_ns as i64),
    }
}

/// Issue 1367 (ROZHODNUTÉ 5827497952) — what the audio ingest does with one packet. Discriminants
/// match the C `GENLOCK_AUDIO_ACT_*` defines.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioHoldAction {
    /// Drop the packet: the hold is [`AudioHoldMode::Pending`].
    Withhold = 0,
    /// A genuine (re)placement: the first placement after a withhold or genlock toggle, or a
    /// timeline discontinuity. Places at the full new term and settles any slew.
    Place = 1,
    /// Nothing changed: append as the ingest decided.
    Continue = 2,
    /// The hold changed while audio plays: keep appending back to back and SLEW the placement by
    /// the term delta through the ASRC resampler ([`audio_slew_step_ns`]).
    Slew = 3,
    /// The hold changed but the source has no ASRC resampler to slew with: the legacy step
    /// re-placement. Counted as an audible STEP.
    Replace = 4,
}

impl AudioHoldAction {
    /// The integer the C helpers use.
    pub fn code(self) -> u8 {
        self as u8
    }
}

/// Issue 1367 — decide one packet. `continuous`: the ingest's own continuity verdict (`push_back`)
/// before any hold logic. `can_slew`: the source's ASRC resampler is active. `slew_pending`: a slew
/// has not finished yet. A hold change never STEPS while audio plays unless the source cannot slew.
///
/// Mirror of `genlock_audio_hold_action`.
pub fn audio_hold_action(
    prev_mode: AudioHoldMode,
    prev_hold_ms: u32,
    mode: AudioHoldMode,
    hold_ms: u32,
    continuous: bool,
    can_slew: bool,
    slew_pending: bool,
) -> AudioHoldAction {
    if mode == AudioHoldMode::Pending {
        return AudioHoldAction::Withhold;
    }
    let changed = mode != prev_mode || hold_ms != prev_hold_ms;
    if !changed {
        if slew_pending && (!continuous || !can_slew) {
            return AudioHoldAction::Place;
        }
        return AudioHoldAction::Continue;
    }
    if !prev_mode.is_active() || !mode.is_active() || !continuous {
        return AudioHoldAction::Place;
    }
    if can_slew {
        AudioHoldAction::Slew
    } else {
        AudioHoldAction::Replace
    }
}

/// Issue 1367 — the ASRC level-target shift (ns) a (re)placement moves the buffer by: the new term
/// minus the effective previous placement (the previous term minus the slew still owed), only when
/// audio was playing before (a first placement has no captured level to move). Every other action
/// shifts nothing at once (a slew shifts the target step by step with each consumed increment).
///
/// Mirror of `genlock_audio_level_shift_ns`.
pub fn audio_level_shift_ns(
    action: AudioHoldAction,
    prev_mode: AudioHoldMode,
    new_term_ns: i64,
    prev_term_ns: i64,
    slew_remaining_ns: i64,
) -> i64 {
    match action {
        AudioHoldAction::Place | AudioHoldAction::Replace if prev_mode.is_active() => new_term_ns
            .wrapping_sub(prev_term_ns)
            .wrapping_add(slew_remaining_ns),
        _ => 0,
    }
}

/// Issue 1367 — the ASRC-rate SLEW of the audio placement: 1000 ppm (0.1 %, ~1.7 cents — the NTSC
/// pull-down magnitude, inaudible), i.e. 1 ms of placement per second. A one-frame (33 ms) relock
/// change settles in 33 s. Mirror of `GENLOCK_AUDIO_SLEW_PPM`.
pub const AUDIO_SLEW_PPM: u64 = 1000;

/// Issue 1367 — the placement slew one audio callback of `dt_ns` consumes from `remaining_ns`
/// (signed: positive = the audio moves LATER, the resampler stretches): `remaining` clamped to
/// `±dt · AUDIO_SLEW_PPM / 1e6`. Mirror of `genlock_audio_slew_step_ns`.
pub fn audio_slew_step_ns(remaining_ns: i64, dt_ns: u64) -> i64 {
    let cap = (dt_ns.saturating_mul(AUDIO_SLEW_PPM) / 1_000_000).min(i64::MAX as u64) as i64;
    remaining_ns.clamp(-cap, cap)
}

/// Issue 1367 — the resampler ppm of one slew step (`step · 1e6 / dt`, 0 for an empty callback).
/// Positive = stretch (the swresample-native sign). Mirror of `genlock_audio_slew_ppm`.
pub fn audio_slew_ppm(step_ns: i64, dt_ns: u64) -> f64 {
    if dt_ns == 0 {
        0.0
    } else {
        step_ns as f64 * 1e6 / dt_ns as f64
    }
}

/// Issue 1367 — BOOK one consumed slew step out of the ingest's smoothing timeline
/// (`next_audio_ts_min`): the resampler stretched this packet by `step_ns` (positive = more
/// samples, the audio later), a deliberate placement move and not source time, so the next expected
/// source timestamp is `next_ts_min − step`. Without it a slew over 70 ms walks the smoothing
/// timeline past `TS_SMOOTHING_THRESHOLD` and the ingest snaps the audio back to the old placement.
/// Wraps like the C `uint64_t` arithmetic. Mirror of `genlock_audio_slew_book_ts_ns`.
pub fn audio_slew_book_ts_ns(next_ts_min_ns: u64, step_ns: i64) -> u64 {
    next_ts_min_ns.wrapping_sub(step_ns as u64)
}

/// Issue 1367 (review round 1) — the slew still owed when the ingest PLACED a packet anyway
/// (`push_back` turned false after the action was decided: a sync-offset change, or no `audio_ts`
/// yet): the placement lands at the full new term, so the owed amount is paid at once and must be
/// folded into the level setpoint and cleared, or the resampler would keep stretching past it.
/// Only for an action that left a slew owed (`Continue` / `Slew`); `Place` / `Replace` already
/// settled it, `Withhold` placed nothing. Returns the level shift (ns) to apply and clear.
/// Mirror of `genlock_audio_placed_slew_fold_ns`.
pub fn audio_placed_slew_fold_ns(
    action: AudioHoldAction,
    placed: bool,
    slew_remaining_ns: i64,
) -> i64 {
    match action {
        AudioHoldAction::Continue | AudioHoldAction::Slew if placed => slew_remaining_ns,
        _ => 0,
    }
}

/// The video delay the pairing offset is measured against: the smoothed MEASURED stamp→present
/// delay when there is one, else the nominal `latency_ms` hold.
///
/// Mirror of `genlock_audio_video_delay_ref_ns`.
pub fn video_delay_reference_ns(smoothed_ns: u64, latency_ms: u32) -> i64 {
    if smoothed_ns > 0 {
        smoothed_ns as i64
    } else {
        genlock_audio_delay_ns(latency_ms) as i64
    }
}

/// The residual A/V pairing offset, in ms (truncated toward zero), between the audio hold actually
/// applied and the video's stamp→present delay: `(applied_audio_delay_ns − video_delay_ns)/1e6`.
/// Zero = paired. Signed (positive = audio held LONGER than the video). An audio source that never
/// held (`applied = 0`) reads `−video delay`.
///
/// Mirror of `genlock_audio_pairing_offset_ms` in `obs-source.c`.
pub fn pairing_offset_ms(applied_audio_delay_ns: i64, video_delay_ns: i64) -> i64 {
    applied_audio_delay_ns.wrapping_sub(video_delay_ns) / NS_PER_MS as i64
}

/// Issue 1367 (review round 2) — where the audio actually sits: the applied hold minus the slew it
/// still owes (a hold change is slewed in at [`AUDIO_SLEW_PPM`], so mid-slew the audio is not yet at
/// the new hold). The pairing offset's audio side, so a slew still owing 33 ms reads −33, not 0.
/// Mirror of `genlock_audio_applied_delay_ns`.
pub fn audio_applied_delay_ns(hold_ms: u32, slew_remaining_ns: i64) -> i64 {
    genlock_audio_delay_ns(hold_ms).wrapping_sub(slew_remaining_ns as u64) as i64
}

/// Issue 1367 (live 25.9.2026 12:31, resolume `sp-slow_video`) — may the ingest APPEND this packet
/// back to back? OBS's own continuity verdict `push_back`, EXCEPT right after the ingest reset its
/// timeline in this packet (`handle_ts_jump` on a timestamp jump over `MAX_TS_VAR` — a sender
/// restart or song change). `reset_audio_data` then empties the buffer and puts BOTH its start
/// (`audio_ts`) and `next_audio_sys_ts_min` on the ARRIVAL instant, so the packet's pre-term
/// timestamp equals it and OBS appends it there: the genlock term never reaches the samples and the
/// hold is silently lost (the buffer level fell 111 → 46 → 13 ms while the audit still read
/// `audio_delay_ms=133`). An ACTIVE genlock hold therefore places that packet at its term.
/// Mirror of `genlock_audio_push_back_allowed`.
pub fn audio_push_back_allowed(push_back: bool, timeline_reset: bool, mode: AudioHoldMode) -> bool {
    push_back && !(timeline_reset && mode.is_active())
}

/// Issue 1367 — the OBS-monotonic instant this packet's first sample ACTUALLY lands in the source's
/// mix buffer: an APPENDED packet goes to the buffer end (`audio_ts + buffered`), a PLACED one to its
/// own timestamp. Wraps like the C `uint64_t`. Mirror of `genlock_audio_actual_place_ns`.
pub fn audio_actual_place_ns(
    appended: bool,
    audio_ts_ns: u64,
    buffered_ns: u64,
    placed_ns: u64,
) -> u64 {
    if appended {
        audio_ts_ns.wrapping_add(buffered_ns)
    } else {
        placed_ns
    }
}

/// Issue 1367 — the placement ERROR of one packet: where it actually landed minus where the genlock
/// hold meant it to land (`in.timestamp` after the term). Negative = the audio sits EARLY (the hold is
/// not in the samples). Two's complement, like the C. Mirror of `genlock_audio_place_error_ns`.
pub fn audio_place_error_ns(actual_ns: u64, intended_ns: u64) -> i64 {
    actual_ns.wrapping_sub(intended_ns) as i64
}

/// Issue 1367 — the EMA weight of one placement-error sample, as a right shift (1/16 per packet, a
/// time constant of 16 packets ≈ 0.2–0.3 s). Mirror of `GENLOCK_AUDIO_PLACE_ERR_EMA_SHIFT`.
pub const AUDIO_PLACE_ERR_EMA_SHIFT: u32 = 4;

/// Issue 1367 — one EMA step of the placement error; an unseeded EMA takes the sample. Division
/// truncates toward zero and the sums wrap, identically in C. Mirror of
/// `genlock_audio_place_error_smooth_ns`.
pub fn audio_place_error_smooth_ns(smoothed_ns: i64, sample_ns: i64, seeded: bool) -> i64 {
    if !seeded {
        return sample_ns;
    }
    smoothed_ns
        .wrapping_add(sample_ns.wrapping_sub(smoothed_ns) / (1i64 << AUDIO_PLACE_ERR_EMA_SHIFT))
}

/// Issue 1367 — the pairing offset's AUDIO side: where the samples REALLY sit. With a measured
/// placement error it is the applied hold plus that error (an owed slew is already in it: the
/// buffer is not stretched yet), so a hold that never reached the samples reads as the gap it is.
/// Without a measurement it falls back to [`audio_applied_delay_ns`] (hold minus the owed slew).
/// Mirror of `genlock_audio_realized_delay_ns`.
pub fn audio_realized_delay_ns(
    hold_ms: u32,
    slew_remaining_ns: i64,
    place_err_ns: i64,
    measured: bool,
) -> i64 {
    if measured {
        genlock_audio_delay_ns(hold_ms).wrapping_add(place_err_ns as u64) as i64
    } else {
        audio_applied_delay_ns(hold_ms, slew_remaining_ns)
    }
}

/// Issue 1367 (design 5845361166) — where a packet SHOULD land, from its RAW stamp: the timestamp the
/// source handed OBS (before the 70 ms TS smoothing snapped it onto `next_audio_ts_min`) plus the
/// same `timing_adjust`, `sync_offset`, `resample_offset` and genlock placement term the ingest adds
/// to `in.timestamp`. For a timecode hold the term carries `− timing_adjust`, so this is the NDI
/// timecode + the live wall→mono offset + the hold + the sync offset. Wraps like the C `uint64_t`.
/// Mirror of `genlock_audio_intended_raw_ns`.
pub fn audio_intended_raw_ns(
    raw_ts_ns: u64,
    timing_adjust_ns: u64,
    sync_offset_ns: i64,
    resample_offset_ns: u64,
    term_ns: i64,
) -> u64 {
    raw_ts_ns
        .wrapping_add(timing_adjust_ns)
        .wrapping_add(sync_offset_ns as u64)
        .wrapping_sub(resample_offset_ns)
        .wrapping_add(term_ns as u64)
}

/// Issue 1425 (E2 slice 1, design 6205974120) — what the per-source ASRC judges one packet by.
/// Discriminants match the C `GENLOCK_AUDIO_ASRC_BASIS_*` defines. Both placement bases put the
/// compensator in its issue-1367 timecode ("placement-judged") mode: level = the placement error,
/// setpoint 0, rate = the stamp advance, jumps booked at 1000 ppm, no unreachable fallback.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsrcBasis {
    /// The arrival servo: the buffer DEPTH against its setpoint.
    Arrival = 0,
    /// Issue 1367: a genlock source placed at its NDI timecode, judged by its landing against that
    /// timecode, setpoint 0.
    Timecode = 1,
    /// Issue 1425: a directly stamped, non-genlock mixed source, judged by its landing against its
    /// OWN stamp, setpoint 0.
    Stamp = 2,
}

impl AsrcBasis {
    /// The integer the C helpers use.
    pub fn code(self) -> u8 {
        self as u8
    }
    /// The `asrc:` line token (`basis=`).
    pub fn token(self) -> &'static str {
        match self {
            AsrcBasis::Arrival => "arrival",
            AsrcBasis::Timecode => "timecode",
            AsrcBasis::Stamp => "stamp",
        }
    }
}

/// Issue 1425 — the basis the ASRC judges this packet by. Only audio that reaches the mix (not
/// MONITOR_ONLY) and has a resampler to correct it is placement-judged:
///
/// - a genlock source on the issue-1367 timecode hold: [`AsrcBasis::Timecode`];
/// - a non-genlock source (`mode` [`AudioHoldMode::Off`]) whose stamps are DIRECT (`direct_ts`: OBS
///   detected them within its 2 s window and applies no `timing_adjust`) — `mbc`, a PulseAudio input,
///   a media clip: [`AsrcBasis::Stamp`], so the launch-random global buffering and the packet-vs-tick
///   phase drop out of its A/V;
/// - everything else (a latency hold, a withheld source, a source on OBS's own `timing_adjust`):
///   [`AsrcBasis::Arrival`].
///
/// Mirror of `genlock_audio_asrc_placement`.
pub fn audio_asrc_placement(
    mode: AudioHoldMode,
    direct_ts: bool,
    monitor_only: bool,
    can_resample: bool,
) -> AsrcBasis {
    if monitor_only || !can_resample {
        return AsrcBasis::Arrival;
    }
    match mode {
        AudioHoldMode::Timecode => AsrcBasis::Timecode,
        AudioHoldMode::Off if direct_ts => AsrcBasis::Stamp,
        _ => AsrcBasis::Arrival,
    }
}

/// Issue 1425 — does the ingest measure this packet's placement error? Under an active genlock hold
/// (the pairing audit) or for a placement-judged basis (its servo input). Only a genlock hold writes
/// the pairing audit facet; the ingest gates that on the mode itself. Mirror of
/// `genlock_audio_place_measured`.
pub fn audio_place_measured(mode: AudioHoldMode, basis: AsrcBasis) -> bool {
    mode.is_active() || basis != AsrcBasis::Arrival
}

/// Issue 1425 (E3 slice S4, design 6225701358) — OBS's `TS_SMOOTHING_THRESHOLD` (obs-source.c): a
/// packet whose stamp is this far or more from the source's own continuation is not snapped onto it.
/// Mirror of `GENLOCK_AUDIO_TS_SMOOTHING_NS` (held equal to `TS_SMOOTHING_THRESHOLD` by a
/// `_Static_assert`).
pub const AUDIO_TS_SMOOTHING_NS: u64 = 70_000_000;

/// Issue 1425 (E3 slice S4, design 6225701358) — does a LOCKED arrival-basis source continue its
/// timeline instead of being re-placed by its stamps? The arrival servo's authority is the buffer
/// depth it captured at the lock; its stamps (a source clock other than the mixer's, e.g. stock VLC's
/// `libvlc_clock()`) drift from the resampled continuation, and at 70 ms OBS would place the packet at
/// its stamp (a 70 ms gap or overwrite of its own audio) or past 2 s drop the whole buffer and re-latch
/// `timing_adjust`. Once synced nothing may move a source's placement at runtime (owner, 16.10.2026),
/// so such a packet rebases the timeline it was compared with and APPENDS.
///
/// Only a mixed (`monitor_only` false) source with a resampler (`can_resample`) whose arrival servo has
/// captured its depth (`level_captured`): `basis` is [`AsrcBasis::Arrival`] for a listen-only or
/// resampler-less source too ([`audio_asrc_placement`]), and those keep OBS's own path, as do timecode-
/// and stamp-basis sources, an unlocked source (the launch alignment) and a difference under 70 ms
/// (snapped anyway). `diff_ns` = |continuation − this packet's timestamp| in the domain being checked
/// (raw stamps or system time). Mirror of `genlock_audio_arrival_rebase`.
pub fn audio_arrival_rebase(
    basis: AsrcBasis,
    monitor_only: bool,
    can_resample: bool,
    level_captured: bool,
    diff_ns: u64,
) -> bool {
    basis == AsrcBasis::Arrival
        && !monitor_only
        && can_resample
        && level_captured
        && diff_ns >= AUDIO_TS_SMOOTHING_NS
}

/// Issue 1367 — the ASRC's error input for one packet, in ms: its placement error (actual − the
/// raw-stamp intended) plus the placement slew still owed. A #1367 hold slew is a deliberate move
/// paid by its own 1000 ppm term: until it is paid the packet is early by exactly what is owed, which
/// is no error of the servo's. Mirror of `genlock_audio_asrc_error_ms`.
pub fn audio_asrc_error_ms(place_err_ns: i64, slew_remaining_ns: i64) -> f64 {
    place_err_ns.wrapping_add(slew_remaining_ns) as f64 / 1e6
}

/// Issue 1367 — a packet's stamp on the OBS monotonic clock: the raw NDI timecode + the live
/// wall→mono offset read for this packet. Its advance between two appended packets is the timecode
/// ASRC's master block (a fleet date step moves the timecode and the offset by the same amount).
/// Mirror of `genlock_audio_stamp_mono_ns`.
pub fn audio_stamp_mono_ns(raw_ts_ns: u64, off_live_ns: i64) -> u64 {
    raw_ts_ns.wrapping_add(off_live_ns as u64)
}

/// Issue 1367 — the signed advance, in seconds, from one stamp to the next (a duplicated slot reads
/// 0 or negative, which adds no rate point). Mirror of `genlock_audio_stamp_interval_s`.
pub fn audio_stamp_interval_s(prev_ns: u64, now_ns: u64) -> f64 {
    now_ns.wrapping_sub(prev_ns) as i64 as f64 / 1e9
}

/// Issue 1425 round 2 — the rate point one packet adds to a placement-judged ASRC's regression.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AsrcRatePoint {
    /// A point is due now: the regression gets `raw_s` against `master_s`.
    pub due: bool,
    /// Its raw advance (the pre-resample duration it covers), s.
    pub raw_s: f64,
    /// Its master block (the stamp advance it covers), s.
    pub master_s: f64,
    /// The next interval starts at the previous packet's stamp, not this one's.
    pub keep_prev_stamp: bool,
}

/// Issue 1425 round 2 — the STAMP basis's rate point that waits one packet: a following packet with
/// no stamp advance still adds its predecessor's samples to it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AsrcRatePending {
    pub raw_s: f64,
    pub master_s: f64,
    pub due: bool,
}

/// Issue 1425 round 2 (design 6206822792) — the rate point of one measured packet. A point needs two
/// appended packets in a row (`contiguous`); `master_s` is the stamp advance from the previous packet
/// and `prev_raw_s` the previous packet's pre-resample duration.
///
/// - **TIMECODE basis (issue 1367, unchanged):** a positive advance is a point now; a non-positive
///   one is a sender's duplicated slot, whose samples are a repeat: no point.
/// - **STAMP basis:** a driver that stamps each packet "arrival minus its own duration" (PulseAudio,
///   WASAPI without device timing) gives a run of packets read at one arrival EQUAL stamps, and only
///   the run's LAST stamp is right. So the point waits one packet (`pending`): a positive advance
///   emits the waiting point and makes this interval the new one; a packet with no advance CARRIES
///   its predecessor's samples into the waiting point (whose interval then ends at the run's last
///   stamp) and the next interval keeps its start stamp. Dropped, those samples read the source slow
///   (round 1's review: +4.9 ms over ~10 min); carried FORWARD into the next interval instead, every
///   run moves one packet of samples between two points and, on 1024-frame packets, each move is a
///   per-window residual over the 10 ms step re-base (the bench's burst feed walked 31 ms).
///
/// A packet that is not contiguous (placed, or no previous packet) starts afresh and drops a waiting
/// point. Mirror of `genlock_audio_asrc_rate_point`.
pub fn audio_asrc_rate_point(
    basis: AsrcBasis,
    contiguous: bool,
    master_s: f64,
    prev_raw_s: f64,
    pending: &mut AsrcRatePending,
) -> AsrcRatePoint {
    let mut point = AsrcRatePoint {
        due: false,
        raw_s: 0.0,
        master_s: 0.0,
        keep_prev_stamp: false,
    };
    if basis != AsrcBasis::Stamp {
        *pending = AsrcRatePending::default();
        if contiguous && master_s > 0.0 {
            point.due = true;
            point.raw_s = prev_raw_s;
            point.master_s = master_s;
        }
        return point;
    }
    if !contiguous {
        *pending = AsrcRatePending::default();
        return point;
    }
    if master_s > 0.0 {
        if pending.due {
            point.due = true;
            point.raw_s = pending.raw_s;
            point.master_s = pending.master_s;
        }
        *pending = AsrcRatePending {
            raw_s: prev_raw_s,
            master_s,
            due: true,
        };
        return point;
    }
    if pending.due {
        pending.raw_s += prev_raw_s;
    }
    point.keep_prev_stamp = true;
    point
}

// Issue 1381 (design 5882391108) — the per-source audio SKEW HOLD across a wall step lives in its
// own path child (this module passed the ~1000-line budget); re-exported, so every path stays.
#[path = "genlock_audio_step_hold.rs"]
mod step_hold;
pub use step_hold::{
    audio_relabel, audio_relabel_book_ns, audio_relabel_pending, audio_stamp_age_ns,
    audio_step_freezes_video, audio_step_hold, audio_step_relabel_jumps,
    audio_step_relabel_pending_starts, audio_step_release_places, audio_step_residual_ns,
    audio_step_unmatched_follow, AudioStepHold, AudioStepRelease, AUDIO_RELABEL_ARRIVAL_JITTER_NS,
    AUDIO_RELABEL_FORWARD_TOLERANCE_NS, AUDIO_STEP_HOLD_MAX_NS, AUDIO_STEP_NOMINAL_GAIN_DIV,
    AUDIO_STEP_NOMINAL_REANCHOR_NS, AUDIO_STEP_NOMINAL_WARM_DIV, AUDIO_STEP_NOMINAL_WARM_PACKETS,
};

/// The audio-parity health of one genlocked source — the reason the LOCK indicator DEGRADES on the
/// audio axis (mirrors the video-side `LockReason` discriminant model). Discriminants match the C
/// `genlock_audio_health` enum and are compared as `u8` by the parity gate.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPairingHealth {
    /// Audio is paired within bound (or the source legitimately carries no audio and is not a
    /// program source — a camera input with `ndi_audio=false` is NOT a fault).
    Ok = 0,
    /// A PROGRAM-feeding source has NDI audio disabled — the audio leg is dark where it must not
    /// be (the acceptance criterion: "the indicator turns DEGRADED when audio is disabled on a
    /// program source").
    AudioDisabledOnProgram = 1,
    /// The ASRC servo is saturated (`|estimated ppm|` at/over the clamp) — the audio sample clock
    /// cannot be disciplined onto the wall clock, so the pairing is not trustworthy.
    AsrcSaturated = 2,
    /// The residual `|pairing_offset_ms|` exceeds HALF a frame interval (issue 1367; it was one
    /// frame while the offset was measured against the pin) — the audio is off the held video by
    /// more than the re-application hysteresis allows.
    PairingOffsetExceeded = 3,
}

impl AudioPairingHealth {
    /// The integer the C `genlock_audio_decide_health` returns — used by the parity gate.
    pub fn code(self) -> u8 {
        self as u8
    }
}

/// The scalarised inputs to the audio-parity health decision — every field a plain scalar so the C
/// mirror is a byte-for-byte port (no floats: the ASRC-saturation float comparison is reduced to a
/// bool by the caller/widget, keeping the parity'd decision integer-exact).
#[derive(Debug, Clone, Copy)]
pub struct AudioPairingFacets {
    /// This source's NDI audio is enabled (`ndi_audio` / `obs_source_audio_active`).
    pub audio_enabled: bool,
    /// This source feeds the program (so its audio being off IS a fault). A monitoring-only /
    /// non-program source with audio off is legitimately silent.
    pub is_program_source: bool,
    /// The ASRC servo is saturated for this source (`|estimated_ppm| >= ASRC_MAX_PPM`, computed
    /// upstream where the float lives). Only meaningful when `audio_enabled`.
    pub asrc_saturated: bool,
    /// The residual pairing offset (ms, signed) from [`pairing_offset_ms`].
    pub pairing_offset_ms: i64,
    /// One frame interval in ms (33 at 30 fps, 16 at 60 fps). The bound is half of it.
    pub frame_interval_ms: i64,
}

/// Decide the audio-parity health from the scalarised facets. Precedence:
/// audio-disabled-on-a-program-source > asrc-saturated > pairing-offset-exceeded > Ok. The pairing
/// bound is HALF a frame, strict: `2·|offset| > frame_interval_ms`.
///
/// Mirror of `genlock_audio_decide_health` in `obs-source.c` — keep both in lock-step (the parity
/// gate compares `decide_audio_health(f).code()` against the C return value over a vector spread).
pub fn decide_audio_health(f: &AudioPairingFacets) -> AudioPairingHealth {
    if f.is_program_source && !f.audio_enabled {
        return AudioPairingHealth::AudioDisabledOnProgram;
    }
    if f.audio_enabled && f.asrc_saturated {
        return AudioPairingHealth::AsrcSaturated;
    }
    if f.audio_enabled
        && f.pairing_offset_ms.saturating_abs().saturating_mul(2) > f.frame_interval_ms
    {
        return AudioPairingHealth::PairingOffsetExceeded;
    }
    AudioPairingHealth::Ok
}

// The two-clock bench (`genlock_audio_pairing_bench.rs`, with the shallow-source bench under it)
// stays in camera-box beside the other benches on its `genlock_grid_bench` (vstack#8); it uses only
// this module's public items.

#[cfg(test)]
#[path = "genlock_audio_pairing_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "genlock_audio_pairing_step_tests.rs"]
mod step_tests;

#[cfg(test)]
#[path = "genlock_audio_pairing_pending_tests.rs"]
mod pending_tests;

#[cfg(test)]
#[path = "genlock_audio_pairing_arrival_tests.rs"]
mod arrival_tests;
