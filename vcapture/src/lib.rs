//! camera-box library
//!
//! This module exports the public APIs for testing and benchmarking.

// #193: the camera APPLIANCE modules are Linux-only — they bind v4l (capture/config/ndi),
// the /dev/fb0 framebuffer + libc ioctl (display/ndi_display), and evdev (the power
// button). The cameras are x86_64 Ubuntu, so these only ever build on Linux. Gating
// them on cfg(target_os="linux") lets the PROBE tooling (recording-verdict, src/bin) build
// for Windows, so the #193 recording decode runs ON stream.lan where the video lives — never
// downloaded to dev1. grab_record calls crate::capture::yuyv_to_gray8, so it is gated in
// lock-step. The probe tree (which the verdict needs) stays cross-platform.
#[cfg(target_os = "linux")]
pub use rig_core::affinity;
// Issue 1487: the V4L2 capture device lives in vstack's av-capture (Linux only, like v4l).
#[cfg(target_os = "linux")]
pub use av_capture::capture;
pub mod build_id;
#[cfg(target_os = "linux")]
pub mod config;
#[cfg(target_os = "linux")]
pub mod display;
#[cfg(target_os = "linux")]
pub mod grab_record;
// Issue 1501: the power button (its double press cycles the cameraman preview, vstack#119). The microphone
// and the VBAN intercom left this crate with camera-box issue 1566 (intercom-cambox.service).
#[cfg(target_os = "linux")]
pub mod power_button;
// vstack#101: a SIGABRT says who sent it and where it hit before the process dies.
#[cfg(target_os = "linux")]
pub mod abort_trace;
pub use rig_core::irq_offload;
// Issue 1487: the NDI sender/receiver lives in vstack's av-ndi (Linux only there).
#[cfg(target_os = "linux")]
pub use av_ndi::ndi;
// (#1113) genlock capture->emit pacing gate — the pure wall-clock decimation math extracted out of
// the 2555-line `ndi.rs` (issue-1111 review). Linux-gated in lock-step with `ndi` (whose
// NDI-timecode grid it complements); pure `u64` logic otherwise, Tier-0 tests on the Linux `test`
// CI job (default features), mirroring the `dupe_decimation` sibling precedent.
#[cfg(target_os = "linux")]
pub mod genlock_pacing;
// #286 — pure genlock timecode-stamp decision (A/V-cut root fix). Portable since it moved to
// rig-core with its own copy of the floor boundary math; its tests run in vstack's CI.
// Issue 1372: it also holds the capture loop's mono->realtime stamp offset (`StampOffset`), re-sampled
// in the frame the wall clock steps. Issue 1487: it lives in vstack's rig-core (portable there).
pub use rig_core::genlock_stamp;
/// Pages on a graphics card, which a monitor turns to at its refresh (vstack#178, #79).
#[cfg(target_os = "linux")]
pub mod card_pages;

// (#889) dupe-preferring decimation for the genlock capture->emit gate — a fast/over-rate
// grabber's internal-buffer repeat gets preferentially shed over the genuine unique tick next to
// it. Linux-gated because it wraps the ndi boundary math (`genlock_pacing::genlock_emit_gate`) and is
// shaped around a raw V4L2 YUYV422 frame; pure logic otherwise, unit-tests Tier-0 on the Linux
// `test` CI job (default features).
#[cfg(target_os = "linux")]
pub mod dupe_decimation;
#[cfg(target_os = "linux")]
pub mod ndi_display;
/// vstack#178: the operator's monitor, shown whole pictures only.
#[cfg(target_os = "linux")]
pub mod operator_screen;

// #464 — the pure Auto-fallback PRESENTER decision (`resolve_presenter_kind`), extracted out of
// `probe::presenter::open_presenter`'s hardware I/O. No probe deps, so it unit-tests Tier-0;
// `probe::presenter` re-exports `PresenterKind` from here so every existing
// `probe::presenter::PresenterKind` reference keeps compiling unchanged.
pub mod presenter_kind;

// #1179 — explicit painter display-mode override (the 2560x1080@100 experiment): pure `WxH@RR`
// parsing + proportional dual-QR geometry scaling + canvas resolution. No probe deps, so it
// unit-tests Tier-0; the probe-gated painter/presenter/kms glue threads the resolved values.
pub mod painter_mode;

// #297 — NDI sender re-announce trigger (pure decision + network signature). Cross-platform
// (no v4l/libc) so it unit-tests Tier-0; the Linux-only IO (interface read + sender re-create)
// lives in `ndi`. Issue 1487: lives in vstack's av-ndi.
pub use av_ndi::reannounce;

// #1362 — cameraman HDMI preview source resolution (the preferred name, else the ONE discovered
// `STRIH-<box> (interkom)` output). Pure + cross-platform so it unit-tests Tier-0; the NDI finder
// loop that feeds it lives in `ndi` and the display loop that drives it in `ndi_display`.
// Issue 1487: lives in vstack's av-ndi.
pub use av_ndi::preview_source;
// Issue 1501: the power button single/double press classifier and the cameraman preview's
// source switch + local-camera frame tap. Pure std, Tier-0.
pub mod button_press;
/// vstack#119: layout 3 of the cameraman preview (geometry, drawing, autofocus's faces), a crate
/// of its own so its mutants test in seconds. Only the Linux display uses it.
#[cfg(target_os = "linux")]
pub use preview_layout;
pub mod preview_tap;

// #367 — colour-scale reference layout (pure geometry + colour table). Cross-platform, no
// probe deps, so it unit-tests Tier-0; the probe-gated framebuffer blit lives in `probe::qr`.
pub use burn_geom::colour_scale;

// #751 — constant-velocity motion sweep (the UFO-test element) for the cam2 painter. Pure
// geometry + position math (no probe deps, unit-tests Tier-0); the probe-gated framebuffer blit
// lives in `probe::qr` and the painter only CALLS it.
pub mod motion_sweep;

// #984 — the QPSK A/V-sync audio marker's default-enable policy (mirrors the colour_scale/
// motion_sweep default-on-under---paint-only shape) AND the pure ALSA HDMI-device-resolution
// decision (mirrors scripts/lib/marker-device-resolve.sh). No probe deps, so it unit-tests
// Tier-0; the probe-gated glue (`aplay -l` exec, PCM open) lives in `src/bin/frame-probe.rs` /
// `probe::qpsk_emit` / `probe::run`.
pub mod audio_marker_policy;

// vstack#151: quiet high steady tones under the marker while the E2E records, so lost samples show.
pub mod pilot_tones;

// #188/#145 — QR-based (QPSK) audio marker, byte-compatible with the norihiro
// obs-audio-video-sync-dock protocol. Pure Tier-0 (encode + decode + estimator); the continuous-feed
// ALSA emitter (`probe::qpsk_emit`) and recording-verdict decode call into this. Supersedes the chirp.
// In vstack's `qpsk-marker` crate since issue 1487; the leading `::` names that crate, not this path.
pub use ::qpsk_marker::qpsk_marker;

// issue 1381 — the QPSK marker demod kernel `scan_markers` (the ONE demod behind
// `qpsk_marker::decode_markers_with_stats` and the live dock's streaming decoder), split out of
// `qpsk_marker`. Pure Tier-0, default features.
pub use ::qpsk_marker::qpsk_marker_scan;

// #1324 — the AUDIO-ONLY QPSK decodability probe decision (pure Tier-0, default features):
// the [4b3/8] preflight's verdict from the demod's decoded markers + stats. No I/O, no probe deps
// (like `qpsk_marker` / `colour_scale`), so it unit-tests on default features; the ffmpeg/WAV glue
// is the probe-gated `recording-verdict --qpsk-probe`.
pub mod qpsk_probe_decision;

// Issue 1367 — never downmix the measurement audio: decode the QPSK marker on EVERY channel of the
// track and keep the lowest channel that clears the decodability floor, else the largest
// self-consistency cluster (pure Tier-0, default features). The --qpsk-probe preflight, --av-sync,
// the fused A/V gate and the live dock all apply this one rule.
pub mod qpsk_channel_select;

// #398 — the LIVE OBS A/V-sync dock decode logic, pure Tier-0 so the vendored C++ dock
// (`vendor/av-sync-dock/src/camera-box-*.hpp`) can MIRROR it and a committed C++ self-test can
// cross-check the mirror against these Rust results. Holds the streaming QPSK marker detector
// (rolling `decode_markers` window + dedup), the rolling densest-cluster offset estimator (robust to
// the CRC-4 false-decode flood the offline path also fights), the live video-QR top-band decode
// geometry, and the Otsu threshold — all with NO probe deps, so it compiles + unit-tests on DEFAULT
// features. The dock's OBS/quirc GLUE stays in `sync-test-output*.cpp`; every DECISION lives here.
pub mod av_sync_dock;
// Issue 1367 — the live dock's per-channel marker decode + channel pick: the Rust reference of
// vendor/av-sync-dock/src/camera-box-channel-pick.hpp, compared push by push with the C++ by
// tests/it/qpsk_channel_pick_parity_1367.rs.
pub mod av_sync_dock_channels;

// #364 — per-camera COLOUR-correctness gate (pure decision + sampler). Iterates the SAME
// `colour_scale` table/geometry, samples each reference patch's mean colour from a frame
// (dodging the burn columns), and decides per-patch + per-camera PASS/FAIL (grayscale collapse,
// hue-shift, out-of-tolerance). No probe deps, so it unit-tests Tier-0; the probe-gated pixel
// sampling + ffmpeg colour pass live in `probe::colour_sample`, and the verdict gate wiring is in
// `bin/recording-verdict`.
pub mod colour_verify;

// #405 / EPIC #406 — pure OBS render-budget verdict. The strict gate signal for whether the
// program RENDER loop (activeFps + averageFrameRenderTime + renderSkipped) holds its frame
// deadline — the REAL render-health signal, not the encoder outputFps that duplicates to target
// and stays green while render chokes (the 2026-07-02 60→27fps burn regression). No probe deps,
// so it unit-tests Tier-0; the rig E2E (recording-e2e.sh live OBS WS GetStats) calls it to gate.
pub mod render_budget;

// issue 1424 — the Rust twin of the vendored libobs header `obs-drm-output-audio-match.h`: which
// ALSA hw PCM carries the fixed HDMI output's own connector (EDID vs per-PCM ELD), its IEC958 switch, and
// how one program-mix block is placed against the picture. Pure, so it unit-tests Tier-0;
// `tests/it/drm_output_audio_1424.rs` compiles the C header and requires the same answers.
pub mod drm_output_audio_match;

// issue 1424 (owner 24.10.2026, design 6386467303 layer 3) — the Rust twin of the vendored libobs
// header `obs-drm-output-retry.h`: when a dormant vk-direct HDMI output retries its start, when a live
// one whose present loop died is released, and how the present loop backs off rebuilding a presentation
// whose monitor went away. Pure; `tests/it/drm_output_retry_1424.rs` compiles the C header and requires
// the same answers.
pub mod drm_output_retry;

// #373 — the zero-loss HEADLINE analyzed-span duration gate (pure decision). A collapsed/partial
// cam2 optical read must not vacuously pass the headline over a handful of frames. No probe deps,
// so it unit-tests Tier-0; the probe-gated `bin/recording-verdict` feeds each node's optical-span
// frame count here to gate the headline alongside contiguity + the optical + colour gates.
pub mod recording_span_gate;

// #461 — burn-less optical zero-loss gate (pure kernel) for a node with NO digital burn (imag-nb,
// EPIC #466 Topology v2). First..=last integer contiguity over the cam2 painted OPTICAL tick,
// deliberately a sibling of (not reused from) `probe::burn_contiguity` so it stays Tier-0
// testable outside the probe feature. No probe deps; the probe-gated `bin/recording-verdict`
// extracts `RecordingFrame::tick` for imag's recording and feeds it here.
pub mod imag_tick_gate;

// #1143 — OBS record-session render accounting (report-only). The imag E2E recording must not
// perturb the measurement: recording with SOFTWARE x264 overloaded the render thread → ~18.4%
// lagged → ~19.5% repeated recorded frames (observer effect). The fix moves the record encoder to
// the Intel iGPU HW ffmpeg_vaapi_tex; this crate-root (Tier-0-testable) struct carries OBS's own
// stop-stats lagged% through the imag partial so a stale encoder is surfaced + attributed.
pub mod record_render_stats;

// #575 — recording START/STOP boundary artifact trim (pure kernel). A recording's genlock-fifo
// pre-roll flush (start) and mux-finalization tail-drain (stop) can inject non-real-time gaps
// that are not pipeline loss. Trims a small, bounded, named lead/tail frame-position window
// before a signal's ids are fed into a contiguity check — trimming by frame POSITION (not by
// decoded VALUE) means a genuine mid-recording drop can never be masked. No probe deps, so it
// unit-tests Tier-0; the probe-gated `bin/recording-verdict` feeds imag's optical tick + digital
// burn samples here before `imag_tick_gate`'s contiguity checks.
pub mod recording_boundary_trim;

// #356 — cross-recording cam1 loss reconciliation (pure kernel). In the recording-verdict MERGE,
// a cam1 REAL DROP read from the clean upstream strih recording that IS decoded in the downstream
// stream recording was proven delivered → re-classify it BURN-UNREADABLE (a strih-recording
// readability gap at the high-latency 60→30 hop), never a chain loss. No probe deps, so it
// unit-tests Tier-0; the probe-gated `bin/recording-verdict` computes the downstream cam1 id set
// and applies the returned downgrade to the cam1 node's classification.
pub mod burn_reconcile;

// #904 — present-by-adjacency inference for a single decoder-missed burn (the #264 class: a crisp
// rendered burn the DECODER alone missed on a delivered frame). Pure, no probe deps, so it
// unit-tests Tier-0 (`rustc --edition 2021 --test src/burn_adjacency.rs`); the probe-gated
// `bin/recording-verdict` builds the per-frame delivered/id sequence and applies the returned
// inference to re-classify BurnUnreadable → BurnUnreadableInferred (report-only; the zero-loss
// fold subtracts inferred misses so only NON-inferable ones count).
pub mod burn_adjacency;

// #365 — frozen-camera freshness gate (pure decision + hash-timeline analysis). Hashes each
// camera's raw NDI input from OBS GetSourceScreenshot at ~1 s cadence; a camera whose hash is
// unchanged for > FREEZE_THRESHOLD consecutive samples is FROZEN. Fail-closed: < 2 successful
// samples → FROZEN. Pure Rust, no probe deps, so it unit-tests Tier-0; the OBS I/O lives in
// `scripts/frozen-camera-gate.py`; the thin CLI binary lives in `src/bin/frozen-camera-gate.rs`.
pub mod frozen_camera;

// #758 item 4 — the frozen-leg classifier: distinguishes a SUSTAINED camera freeze (hard-fail)
// from isolated stale-replay frames (informational-only) from a segment's own copies/frames/
// duration (the SAME data probe::recording_segments::CamboxSegment already computes). Pure
// Rust, no probe deps, no image/rqrr — unit-tests Tier-0.
pub mod frozen_leg;

// #895 — re-attributes a frozen_leg window to self_heal_reset when a capture_rate_selfheal (#663)
// USB reset correlates with it, so a self-heal reset firing mid-measurement is never again
// misreported as a frozen camera. Extends frozen_leg's classification; pure, no probe deps —
// unit-tests Tier-0.
pub mod self_heal_attribution;

// #89 — pure DXGI device-lost (GPU TDR / driver-internal-error) log-signature matcher, extracted
// from `probe::obs_log_audit` (#81) to a crate-root pure module so the default-feature
// watchdog/self-heal pipeline can share the exact same match — never a second drifting copy.
// No probe deps, so it unit-tests Tier-0.
pub mod dxgi_device_lost;

// #391 — broadcast-OBS liveness/wedge verdict (pure decision). Stream OBS was hung
// "(Not Responding)" ~25h (obs64 pegged ~168% CPU, 16.0% render-lag) with nothing
// detecting it. This is the strict Tier-0 kernel: GetStats (always available from a
// dev1 timer over OBS WS) + optional agent/MCP-only process signals (obs64 count /
// Responding / CPU%) -> HEALTHY / WEDGED-RENDER-LAG / WS-DEAD / FPS-ZERO /
// OBS-COUNT-WRONG. No probe deps, so it unit-tests Tier-0; the OBS I/O lives in
// `scripts/obs-liveness-probe.py`; the thin CLI binary lives in
// `src/bin/obs-watchdog-gate.rs`.
pub mod obs_watchdog;

// #411 — Windows-local unattended self-heal for the #391 liveness watchdog (pure decision).
// #391 shipped DETECT + ALERT only — recovery still needed an agent to see a Discord alert
// and run launch-obs-genlock.sh via the win-* MCP, which fails the exact overnight/unattended
// case the watchdog exists to cover. This is the RECOVERY-decision + AHK-sequencing kernel: a
// confirm-threshold, a min-interval throttle, a single-recovery-in-flight lock, the ordered
// step plan that makes an AHK double-launch impossible by construction, and the post-recovery
// verify rule. Reuses `obs_watchdog::classify` unchanged as the wedge verdict — never
// reimplements it. No probe deps, so it unit-tests Tier-0; the Windows-side mechanism (recovery
// PowerShell + Task Scheduler XML) is emitted by `scripts/obs-self-heal-install.sh`.
pub mod obs_self_heal;

// #137 — OBS-restart A/V-sync SURVIVAL verdict (pure decision). An OBS stop→start
// sometimes drifts the video↔audio offset by ~200-300ms and destroys lipsync, with
// nothing automatic to catch it. This is the strict Tier-0 kernel: a BEFORE and AFTER
// `recording-verdict --av-sync` measurement (#188) -> PASS / FAIL / UNKNOWN, fail-closed
// on measurement quality so an untrustworthy decode can never manufacture a false PASS.
// No probe deps, so it unit-tests Tier-0; the rig I/O (two bracketing recordings around
// a real OBS restart) lives in `scripts/recording-e2e.sh`'s optional `AV_RESTART_GATE`
// step; the thin CLI binary lives in `src/bin/av-restart-sync-gate.rs`.
pub mod av_restart_sync;

// #286 — 4-camera MUTUAL phase-sync offset kernel (pure decision). Given each camera's
// measured cam→strih latency, computes the per-source genlock-latency offset that makes all
// cameras release the SAME captured instant at the SAME wall-clock time: the slowest camera at
// the floor, every faster camera held back by its deficit. No probe deps, so it unit-tests
// Tier-0; the probe-gated measurement lives in `probe::recording_latency`'s
// `n_camera_strih_samples` / `n_camera_median_latency_ms`, and the OBS-WS apply + persist
// controller is `scripts/phase_sync_calibrate.py` (mirrors this module's math in Python).
pub mod phase_sync;

// #109 — restart-survival ZERO-LOSS verdict (pure decision), the exact sibling of
// `av_restart_sync` for the #186 delivery signal instead of the #188 A/V-sync signal. A BEFORE
// and AFTER `recording-verdict --json` report -> PASS / FAIL / UNKNOWN, fail-closed on any
// internally-inconsistent report so a corrupt/mismatched JSON can never manufacture a false
// PASS. No probe deps, so it unit-tests Tier-0; the rig I/O (two bracketing recordings around a
// real OBS restart AND a real PC reboot of strih+stream) lives in `scripts/recording-e2e.sh`'s
// optional `ZERO_LOSS_RESTART_GATE` step; the thin CLI binary lives in
// `src/bin/zero-loss-restart-gate.rs`.
pub mod zero_loss_restart_survival;

// #272 — genlock arrival-jitter audit-log parser + per-run reserve→loss summarizer. Turns
// the #148 periodic `genlock-fifo audit` log line into, per source, the DELTA loss/
// backpressure counters over a captured window plus the head-skew jitter distribution —
// the "did lowering the reserve introduce loss, how big is the real arrival jitter"
// answer the #272 investigation needs. No probe deps, so it unit-tests Tier-0; the thin
// CLI binary lives in `src/bin/genlock-jitter-report.rs`. See
// `docs/genlock-latency-floor-rationale.md`.
pub mod jitter_audit;

// #811 — resolume-snv (CG box) frame-loss-free playback verdict. Given ONE
// resolume NDI input's genlock-FIFO AuditSummary window (from the jitter_audit
// pipeline above), decide PASS/FAIL against the ticket's acceptance bounds
// (skew flat ±20 ms + zero drop/underrun/relock/late-hold/backward-regime
// deltas). Cadence-agnostic (resolume is a non-60 CG source, #787). Pure
// Tier-0 std, self-contained (standalone-rustc testable); the crate consumer
// is `genlock-jitter-report --verdict-source`.
pub mod resolume_playback;

// #771 — MV fps observability: parse the vendored libobs `multiview-audit:` log line (the
// per-projector real render cadence emitted every ~5s by render_display()) + apply the
// target − tol alarm floor (target = canvas/effective_divisor; byte-identical to
// obs_multiview_floor_fps() in obs-display-budget.h, #776). #1212: the floor is
// area-independent (the issue-1110 4K report-only sentinel is retired) and gate_log judges the
// MEDIAN of each projector's recent window, not one bursty sample.
// Pure Tier-0 (no probe/OBS/rig); the E2E-preflight / drift-guard consumer is the thin
// `src/bin/mv-fps-gate.rs`. The receive-side NDI cadence is separate (jitter_audit above).
pub mod mv_audit;

// #1029 — PROGRAM-render observability: parse the vendored libobs `program-render-audit:` log
// line (the PROGRAM output's own render_fps + renderSkipped/lagged delta emitted every ~5s by
// obs_graphics_thread_loop()) + the `is_render_path_jump` discriminator. Pure Tier-0 (no
// probe/OBS/rig), report-only (the gate for this class is issue 798). Sibling of mv_audit (the
// monitoring-surface render cadence) and jitter_audit (the receive-side NDI cadence).
pub mod program_render_audit;

// #624 — cross-camera cam2->camera switch-latency SPREAD gate (pure decision): given each
// camera's measured cam2->camera median (p50) latency (the per-camera photon->dequeue latency
// d_X baked in by the #286 root cause), computes the cross-camera spread and gates it against
// the SPREAD_THRESHOLD_MS bound (24ms since issue 1120; was #624's 16ms half-frame — recalibrated
// for the CAM1 grabber residual, issue 1110). No probe deps, so it unit-tests
// Tier-0; the probe-gated measurement (generalizing `probe::recording_latency::
// cam2_cam1_samples_from_burn`/`_from_flip` from cam1-only to cam1/cam3/cam4, per
// `--switch-schedule` window) lives in `bin/recording-verdict`.
pub mod switch_latency;

// issue 1144 — SWITCH-IN TRANSIENT classifier (pure, REPORT-ONLY attribution): recognizes an imag
// NDI-receiver spin-up burst right after a program cut (a dense leading burn-loss burst that
// recovers) so the report-only imag content gate attributes it to the cold-cut measurement instead
// of failing on it. Called by the probe-gated `bin/recording-verdict` imag per-segment sweep.
pub mod switch_in_transient;

// #312 item 2 (PR A) — per-camera A/V-sync WINDOW POOLING (pure decision): given a camera's
// per-`--switch-schedule`-window candidate offset lists (`qpsk_marker::av_offset_candidates`,
// computed per window in the probe-gated `bin/recording-verdict` from that window's decoded
// `(tick, video_ts)` samples), pools them and decides the fail-closed per-camera verdict
// (`AvSyncVerdict::Measured`/`Unknown`) — never a fabricated number from too few samples or a
// scattered non-cluster. Also holds `window_ticks`, the pure `(tick, video_ts)` builder shared
// by every camera's window (mirrors `probe::av_sync_recording::av_sync_from_recording`'s
// identical whole-recording construction, LEFT UNTOUCHED). No probe deps, so it unit-tests
// Tier-0; fuses into `all_cambox_continuity` / `all_cambox_latency`'s SAME `--switch-schedule`
// sweep. PR A reports `all_cambox_av_sync`; it does NOT gate the headline (PR B / #624
// deliverable 4 wires the ±20ms bound on top of this).
pub mod av_window;

// vstack#145 — the A/V offset with the walking wait of cam2's free-running display taken out: the
// picture's delay from its real flip (`--painter`) against the marker's delay from its emit stamp.
// Reported beside today's value in `all_cambox_av_sync`, never judged.
pub mod av_flip_time;

// issue 1404 Task 5 part b — `recording-verdict --av-sync --av-run <run>`: the A/V of a SELF-MARKED
// run (the camera-box measurement clip, 911016) paired through its OWN dual-QR tick and its own
// marker in the same recording, instead of the cam2 painter's tick. The pure tick source (the
// selected run's per-frame tick + the restart refusal); the probe glue
// (`probe::av_sync_recording`) decodes and pairs through the same calls as the painter path.
pub mod av_run_pairing;

// issue 1404 (the CI timeout of the probe CLI test) — what the `--av-sync` video decode asks the
// #207 fast-path gate for: `--av-run <run>` exactly its own dual-QR (no node burn it cannot
// carry), the painter path today's cam1/strih/stream set after a cheap head that stops a recording
// with neither a cam2 tick nor a rig burn. Pure, so it unit-tests Tier-0.
pub mod av_sync_decode_plan;

// #656 — capture-delivery-rate sanity check (pure decision, prevention item 1). Given the
// periodic captured-fps sample the appliance's own capture loop already computes, decides
// whether the box's capture device has silently drifted off its negotiated rate for enough
// CONSECUTIVE report windows to be a real defect (e.g. a USB capture dongle re-negotiating
// ~64fps instead of a configured 60fps, #656's cam1 ShadowCast 2 root cause) rather than a
// momentary blip. No probe deps, so it unit-tests Tier-0; `src/main.rs`'s capture loop calls it
// every ~5s report window and logs a WARN when it fires.
// Issue 1487: lives in vstack's av-capture.
pub use av_capture::capture_rate_health;

// #663 — capture-delivery-rate SELF-HEAL: given a `capture_rate_health::should_warn`-confirmed
// sustained deviation, decides WHEN to automatically USB-reset the defective grabber (rate-limited
// so a dying grabber can't reset-loop forever, escalating to a CRITICAL "replace the hardware" log
// once the fix keeps not holding) and performs the actual sysfs `authorized` toggle. No probe
// deps, so the decision logic unit-tests Tier-0; `src/main.rs`'s capture loop calls it right after
// the #656 WARN fires.
pub mod capture_rate_selfheal;

// #1128 — fast-capture grabber STUCK detector (ShadowCast ~62.5 fps + persistent corrupted). The
// discriminator the existing capture_rate_selfheal lacks: over-rate AND persistent corrupted, both
// sustained, so a benign over-rate wobble (0 corrupted, absorbed by the decimation gate — #909) is
// never declared stuck. Pure decision + report-line formatting, no probe deps — Tier-0 tested; the
// dev1 alert watchdog greps the `#1128 grabber STUCK` marker this module's message emits.
pub mod grabber_stuck;

// #1193 — cam2 ShadowCast SUSTAINED-OVER-RATE detector: the 3rd self-heal trigger. Keys on the
// COMBINED signature over-rate (cap-1s buckets) AND dupe-victim shed churn, both sustained — the
// churn band is the discriminator (a benign over-rate wobble sheds 0, absorbed by the decimation
// gate) exactly as #1128's corrupted band is. Pure decision + report-line formatting (the cooldown
// predicate moved to capture_rate_selfheal in #1201), no probe deps — Tier-0 tested; funnels into
// the shared capture_rate_selfheal USB-reset path (gated off by
// CAMERA_BOX_GRABBER_OVERRATE_SELFHEAL) via a new SelfHealMessages const.
pub mod capture_overrate;

// #1200 — cam3 ShadowCast LATCH-HALVING detector: the 4th self-heal trigger. Keys on the
// capture-side byte-identical dupe FRACTION (reusing the #889 content_hash): healthy 30fps-into-60fps
// is ~0.5 (each unique 2x), latch-halved is ~0.75 (each unique 4x, 15 unique/s in 60fps) — bands
// non-overlapping with a dead-zone, the discriminator role #1128's corrupted band / #1193's shed
// churn play. Blind spot the other three miss: correct 60fps pace, 0 over-rate, 0 corrupted. Pure
// decision + report-line formatting (the cooldown predicate moved to capture_rate_selfheal in
// #1201), no probe deps — Tier-0 tested; funnels into the shared capture_rate_selfheal USB-reset
// path (gated off by CAMERA_BOX_GRABBER_HALVING_SELFHEAL).
pub mod capture_latch_halving;

// #625 — order-independent REAL-DROP ("gap") detection for the all-cambox painted-tick window
// continuity check: the stream recording is documented (`#133`/`#196`/`#216`) to occasionally
// deliver frames "softened"/out of order (a one-frame-late 60->30 straddle); a RECORDED-order
// walk misreads that benign reorder as a backward-jump fault plus an inflated forward jump,
// manufacturing phantom gaps on a genuinely zero-real-drop recording. No probe deps, so it
// unit-tests Tier-0; the probe-gated `probe::recording_segments::window_segment` calls this
// instead of its own inline recorded-order walk.
pub mod painted_tick_gaps;

// #859 — PAINTER-PACING attribution: from the cam2 painter's own `tick,gen_ts_ns,flip_ts_ns`
// ground-truth CSV, decide whether a residual captured duplicate is the painter's own stall
// (missed DRM-vsync deadline / repeated tick) or downstream (monitor/camera/splitter optical beat
// or strih/stream genlock FIFO). Crate-root pure seam (Tier-0 testable); surfaced report-only under
// `all_cambox_continuity.painter_pacing` by recording-verdict. Never gates.
pub mod painter_pacing;

// Issue 1387: every `frame-probe --paint-only` thread runs below camera-box's unit nice, so the
// JPEG XS encoder on cam2's general cores never starves the measurement painter (it painted
// ~47 fps and broke the QPSK marker chain). The /proc parse is pure; the setpriority glue is
// cfg(target_os = "linux") on the existing libc dep.
pub mod painter_priority;

// #859 — the genlock FIFO's BACKLOG-STORM threshold, made latency-relative. `obs-source.c`'s bare
// `GENLOCK_QDEPTH_RELOCK 6` was calibrated on "steady depth is ~1-2 at any skew" (its own comment),
// which is false for a source configured DEEP: the stream box's `NDI 2ME PGM` sits at depth 29 on
// the 923 ms latency #856's A/V controller must set, so the backlog branch fires every tick and
// sheds a frame on every jitter excursion. No probe deps, so it unit-tests Tier-0; the probe-gated
// `probe::genlock::ReleaseCadence` and the C `GENLOCK_QDEPTH_RELOCK` both derive from here.
pub use rig_core::genlock_backlog;

// issue 1367 — the N==1 PIN-DERIVED DEPTH: a deep single-cadence input (the stream `NDI 2ME PGM`)
// settles on `ceil((pin - 1 us) / interval) + 1` frames after every restart, read from the
// presented age at the render tick's scheduled instant (shed one frame when deeper, hold one tick
// when shallower, only while the tick is on the grid). `genlock_backlog::should_converge_phase`
// stays inert for N==1; the SOURCE wrappers (the C `genlock_should_converge_phase`, the probe
// `ReleaseCadence`) route an N==1 tick here, and the C `genlock_n1_*` helpers in obs-source.c are
// held identical by `tests/it/genlock_relock_selection_parity.rs`.
pub use rig_core::genlock_n1_depth;

// #1355 — ONE per-second genlock frame grid: the sender stamps, the receiver ts-align deadline
// and the render tick all floor on the same per-second grid, so the receiver no longer walks
// 10 ns/s (0.864 ms/day) against the senders. In rig-core, std-only (Tier-0 verifiable); the C
// port `vendor/obs-studio/libobs/obs-genlock-grid.h` is held identical by the committed parity
// gate in `tests/it/genlock_grid_parity_1355.rs`.
pub use rig_core::genlock_grid;

// Issue 1357 — which cores the vendored genlock render tick may be pinned to: only the cores that
// are both isolated and nohz_full, never a fallback pair. Crate-root + std-only (Tier-0); the C port
// in obs-genlock-render-tick-pin.h (included by obs-video.c) is held identical by the committed gate
// `tests/genlock_render_tick_pin_1357.rs`.
pub mod genlock_render_tick_pin;

// #1355 part 2 — the grid-drift bench: the deep N==1 stream `NDI 2ME PGM` FIFO fed by the
// strih-snv sender, simulated tick by tick with the production decision functions under the
// measured rig statistics; reproduces the live 31/32 depth flip on the 1970 grid and proves the
// per-second grid removes it. Crate-root + default features (Tier-0), no OBS.
pub mod genlock_grid_bench;

// Issue 1367 slice D1 — the GRID-EXACT N>=2 conveyor: an N>=2 source (a 60 fps camera into the
// 30 fps strih canvas) presents the stamp `grid_floor(T − 50 ms − pin, canvas / N)` at render tick
// T — a pure function of the tick and the pin, so every camera lands on the same frame after every
// restart. Crate-root + std-only (Tier-0); the C `genlock_n2_*` block in obs-source.c is held
// identical by `tests/it/genlock_n2_grid_parity_1367.rs`, and the probe `ReleaseCadence` delegates
// its N>=2 ticks here.
pub use rig_core::genlock_n2_grid;

// Issue 1367 slice D1 — the 60-into-30 two-clock bench of the grid-exact N>=2 conveyor: seven
// cameras with the arrival lag measured on strih-snv 28.9.2026, random receiver restarts; every
// camera presents the same frame on every restart. Test-only.
#[cfg(test)]
mod genlock_n2_grid_bench;

// Issue 1367 slice D2 — the per-stream capture PHASE tracker: a least-squares fit of the camera
// period + phase over the V4L2 sequence number and capture time, with slot hysteresis, so a
// free-running camera crossing a slot edge (~17 min) costs ONE duplicate or ONE missing slot
// instead of a 15-20 s burst of random flips. `main.rs` stamps the NDI timecode and drives the
// emit gate (`dupe_decimation::DecimationGate::note_stamp_slot`) from it while it is locked and
// 1:1. Crate-root + std-only (Tier-0).
// Issue 1487: lives in vstack's av-capture (with `source_phase`).
pub use av_capture::capture_phase;
// vstack#93: pictures missing in the capture timestamps beyond the sequence gaps.
pub use av_capture::picture_gaps;

// Issue 1367 slice D2 — the two-clock bench of the capture phase tracker: a +-16 ppm camera with
// the measured crossing-burst jitter through the REAL poll-time gate (today) and the stamp-driven
// gate (the tracker). Test-only; Linux-gated with `dupe_decimation`.
#[cfg(all(test, target_os = "linux"))]
mod capture_phase_bench;

// A stamp-driven stream must never read as over-rate to the gate: the fastest 1:1 period the
// tracker keeps (the band's exit edge) stays above the gate's over-rate takt threshold (60.3 fps).
#[cfg(target_os = "linux")]
const _: () = assert!(
    (1_000_000_000u64 / 60) * (1_000_000 - capture_phase::STAMP_MODE_EXIT_RATE_PPM) / 1_000_000
        > dupe_decimation::RETIRE_MIN_TAKT_INTERVAL_NS
);

// Issue 1372 — the ONE wall-step detector of the genlock render tick: a coordinated dantesync fleet
// DATE step (the wall moves, the media clock does not) re-grids the tick in ONE tick instead of the
// 2 ms/tick slew-back that left the tick and the sender's floored stamps off phase. Crate-root +
// std-only (Tier-0 verifiable); the C twin `vendor/obs-studio/libobs/obs-genlock-wall-step.h` is held
// identical by the committed parity gate `tests/it/genlock_wall_step_parity_1372.rs`.
pub use rig_core::genlock_wall_step;

// Issue 1367 (ROZHODNUTÉ 5857354949) — the genlock audio-buffering FLOOR: every OBS launch starts
// with the same mix-window buffering (85 ms at 48 kHz, raised on the first audio tick) and OBS's own
// dynamic increase stays active above it, so the stream `mbc` ASRC level (its A/V position) no
// longer depends on a startup race; plus the band that keeps the #1355 absolute level target within
// the level servo's reach. Crate-root + std-only (Tier-0); the C twin
// `vendor/obs-studio/libobs/obs-genlock-audio-buffering.h` is held identical by the committed
// parity gate `tests/it/genlock_audio_buffering_parity_1367.rs`.
pub use rig_core::genlock_audio_buffering;

// Issue 1372 — the two-clock WALL-STEP bench: the logged −51 ms fleet date step replayed against the
// render tick + sender stamp, the LOCK indicator's qpc_drift verdict and the stream `mbc` ASRC (a
// confirmed 44 ms sample loss paid back at 1000 ppm). Test-only.
#[cfg(test)]
mod genlock_wall_step_bench;

// Issue 1372 part B — the genlock receive FIFO relabels its OLD-EPOCH frames by the booked wall step
// (queued at the booking, late arrivals while the sender has not stepped, one latency window at
// most), so the nightly dantesync fleet date step costs no frame on an input whose sender's stamps
// follow its own step (a cambox's stamps follow within one frame: `genlock_stamp::StampOffset`). A booking
// reaches only a source that was releasing at the step. Crate-root + std-only (Tier-0); the C twin
// `vendor/obs-studio/libobs/obs-genlock-fifo-relabel.h` is held identical by the committed parity
// gate `tests/it/genlock_fifo_relabel_parity_1372.rs`.
pub use rig_core::genlock_fifo_relabel;

// Issue 1372 part B — the two-clock bench of the relabel: the measured +1543.16 ms and the quantized
// +1600 ms step against the deep N==1 2ME PGM, the shallow cg feed and an N>=2 camera, the sender
// stepping 0–30 ms either side of the receiver; the camera through the production cambox stamp
// offset (`genlock_stamp::StampOffset`). Test-only; Linux-gated with `genlock_stamp`.
#[cfg(all(test, target_os = "linux"))]
mod genlock_fifo_relabel_bench;

// Issue 1372 part A — the Windows OBS media clock runs at the dantesync-disciplined system-time rate: the
// vendored `os_gettime_ns()` (platform-windows.c) integrates QPC deltas at the system-time rate
// `inc / adj` from GetSystemTimeAdjustmentPrecise, rebasing on a rate change. Crate-root +
// std-only (Tier-0 verifiable); the C block is held identical by the committed parity gate
// `tests/os_clock_discipline_parity_1372.rs`, which lifts it and runs it on a fake Win32 layer.
pub mod os_clock_discipline;

// Issues 1372, 1381 and 1439: the obs-vban pacing, receive-timeline and concealment Rust
// authorities moved to obs with their parity gates (issue 1505): obs:tests/vendored/tests/support/
// vban_{pacing,receive_timeline,conceal}*.rs, checked by obs:tests/vendored/tests/vban_*.rs.

// #1298 — the pure LOCKED/DEGRADED/UNLOCKED decision for the in-OBS genlock statusbar
// indicator. Crate-root + std-only so it is Tier-0 verifiable; the C port in
// `vendor/obs-studio/frontend/widgets/GenlockLockState.hpp` is held identical by the
// committed parity gate `tests/it/genlock_lock_state_parity.rs`.
pub use rig_core::genlock_lock_state;
// Issue 1387: the in-OBS JPEG XS indicator decision (OFF / OK / DEGRADED / DOWN) + the Sources-dock
// transport tag. The C port is vendor/obs-studio/frontend/widgets/GenlockJxsState.hpp, parity-gated
// by tests/it/genlock_jxs_state_parity_1387.rs.
pub use rig_core::genlock_jxs_state;

// #1303 — the pure receiver-side AUDIO ↔ video-FIFO pairing decision (issue 1367: audio placed at
// its NDI timecode + the video's MEASURED stamp→present delay through the live wall→mono offset;
// the two-clock bench stays here as a test-only child of this re-export). Std-only; the C
// mirror (`genlock_audio_*` in `vendor/obs-studio/libobs/obs-source.c`) is held identical by the
// committed parity gate `tests/it/genlock_audio_pairing_parity.rs`.
#[allow(unused_attributes)] // only the test build reads the path: no src/genlock_audio_pairing/ exists
#[path = "."]
pub mod genlock_audio_pairing {
    pub use rig_core::genlock_audio_pairing::*;
    #[cfg(test)]
    #[path = "genlock_audio_pairing_bench.rs"]
    mod bench;
}

// Issue 1367 (design 5845361166) — the two-clock bench of the TIMECODE mode of the per-source ASRC: a
// genlock source placed at its NDI timecode is judged by where each packet lands against its stamp,
// never by arrival timing (a skipped / duplicated slot, a restart catch-up, a date step, a stamp leap
// placed at its stamp). Drives `asrc_bench::RealtimeAsrcCompensator` through the production ingest
// decisions of `genlock_audio_pairing`. Test-only.
#[cfg(test)]
mod asrc_timecode_bench;

// Issue 1425 (E2 slice 1) — the two-clock bench of the STAMP basis of the per-source ASRC: a directly
// stamped, non-genlock, mixed source (`mbc`, a PulseAudio input, a media clip) is judged by where each
// packet lands against its OWN stamp, so its A/V no longer depends on the launch-random global audio
// buffering or packet-vs-tick phase. Drives `asrc_bench::RealtimeAsrcCompensator` through the
// production ingest decisions of `genlock_audio_pairing`. Test-only.
#[cfg(test)]
mod asrc_stamp_bench;

// #1303 part 4 — the report-only per-box-class certified-table AUDIO-parity audit (camera inputs
// silent, sp-*/cg/program inputs audio). Deploy-time preflight logic (no runtime OBS path, no C
// mirror); crate-root + std-only so it is Tier-0 verifiable and is the canonical table the bash
// replica `scripts/lib/genlock-forced-table-audit.sh` mirrors (pinned by
// `tests/genlock_forced_table_audit_1303.rs`).
pub mod genlock_forced_table_audit;

// #660 — the fbdev "visible page" byte range to BLANK on `probe::kms::KmsPresenter` teardown, so
// releasing DRM master reveals a deterministic black frame instead of whatever ARBITRARILY OLD
// content another writer (the fbdev-fallback presenter, or camera-box's own `--display` module)
// last left in `/dev/fb0`'s memory — the root cause of a stale, unrelated run's QR content
// decoding at the imag optical read's recording tail. No probe deps, so it unit-tests Tier-0; the
// probe-gated `probe::fb::blank_fbdev` (the actual ioctl + write) uses this geometry decision.
pub mod fb_blank;

// #1186 — graceful in-process shutdown for the frame-probe painter: an async-signal-safe
// SIGTERM/SIGINT/SIGHUP handler sets a flag the painter loops poll, so a `systemctl stop
// cam2-painter.service` runs the SAME issue-660 `blank_fbdev` teardown a clean self-exit does
// (SIGTERM's default disposition skips `KmsPresenter::Drop`, leaving a stale frame on /dev/fb0).
// The PURE half (flag + `painter_should_continue`) is std-only and Tier-0-tested; the `install()`
// sigaction glue is cfg(target_os="linux") on the existing `libc` dep, compiled by CI.
pub mod shutdown;

// #707 — NDI blocking-send STALL diagnostic (pure decision). Given how long a SINGLE blocking
// `NDIlib_send_send_video_v2` call took and the sender's configured frame interval, decides
// whether THIS call stalled — the missing direct evidence the #656/#663/#665/#666/#707
// emit-rate-deficit family has never had (only the downstream 5s-averaged emitted-fps symptom
// was ever measured). No probe deps, so it unit-tests Tier-0; `ndi::NdiSender::
// send_frame_data_with_timecode` times the real call and WARNs via this decision.
// Issue 1487: lives in vstack's rig-core.
pub use rig_core::send_stall;

// #1242 — per-camera NDI SEND stagger inside the genlock frame slot (pure decision): camera N hands
// its frame to the NDI SDK (N-1) x STAGGER_US after its emit-gate decision so the seven per-tick
// bursts no longer land on the strih-snv 2.5 GbE switch port at once. Camera number from the box's
// own OS hostname (CAM<N>), clamped inside the slot; the emit grid and the FLOOR-boundary timecode
// are untouched. No probe deps, so it unit-tests Tier-0; `main.rs`'s capture loop applies it.
// Issue 1487: lives in vstack's av-ndi.
pub use av_ndi::send_stagger;
// Issue 1487: the camera-box binary's log filter names every crate that logs for it.
pub mod log_filter;
// Issue 1540 slice 2: the cambox side of the dcontroller video-monitoring contract -- cumulative
// capture/emit/NDI/JPEG XS counters (atomics folded once per 5-s window off the realtime path)
// and the read-only std HTTP endpoint `GET :8896/video.json` that serves them.
pub mod cambox_status;
pub mod cambox_video_http;
pub mod cambox_video_stats;
// vstack#126: the settings dcontroller sets over `/api/config` (the JPEG XS target), and the link
// that follows them at run time.
pub mod camera_config;
/// vstack#134: the camera's own on/off, `PUT /api/state`.
#[cfg(target_os = "linux")]
pub mod capture_power;
pub mod capture_watchdog;
#[cfg(target_os = "linux")]
pub mod config_api;
#[cfg(target_os = "linux")]
pub mod jxs_switch;
#[cfg(target_os = "linux")]
pub mod usb_workers;
// Issue 1387: the JPEG XS link, in vstack since issue 1487 (`camera-box-jxs`): the pure wire
// format, bpp and congestion control on every platform; the cambox sender (off without
// a target) and the receive side on Linux. The codec needs the `jxs` feature.
pub use camera_box_jxs::{jxs_auto_bpp, jxs_bench, jxs_congestion, jxs_link};
#[cfg(target_os = "linux")]
pub use camera_box_jxs::{jxs_recv, jxs_send};
// The send-stagger clamp must stay strictly below the buffered-dequeue fraction its idle-wait
// add-back relies on (a genuinely buffered frame must still read as buffered after the sleep is
// added back) — checked here against the REAL constant, so changing either one breaks the build.
const _: () = assert!(
    (send_stagger::MAX_OFFSET_SLOT_PERCENT as f64)
        < capture_stall::BUFFERED_DEQUEUE_FRACTION * 100.0
);
// The 5 s OVERSLEEP warning's fraction is the same buffered-dequeue fraction (kept std-only in
// `send_stagger`, pinned equal here).
const _: () =
    assert!(send_stagger::ADDBACK_SOUND_FRACTION == capture_stall::BUFFERED_DEQUEUE_FRACTION);

// #707 — V4L2 capture DEQUEUE stall diagnostic (pure decision). Given how long a SINGLE blocking
// `process_frame` dequeue (`self.stream.next()`, a VIDIOC_DQBUF under the hood) took and the
// capture device's own configured frame interval, decides whether THIS dequeue stalled — the
// capture-side half of the observability pair `send_stall` started on the NDI-send side. No probe
// deps, so it unit-tests Tier-0; `main.rs`'s own capture loop times the real dequeue (via
// `capture::FrameInfo::dequeue_duration_ms`) and WARNs via this decision.
// Issue 1487: lives in vstack's av-capture.
pub use av_capture::capture_stall;

// #726 — presentation-cadence EVENNESS metric (pure decision). Given the per-frame painted-tick
// sequence in RECORDED order (the same `SegmentFrame.tick` data `probe::recording_segments::
// window_segment` already extracts), classifies whether a recording's 60fps->30fps downsample is
// SMOOTH (uniform `expected_step` cadence) or JUDDERY (paired duplicate+catchup spacing — the
// "15fps-like" live-event symptom the existing loss/continuity gates were blind to). No probe
// deps, so it unit-tests Tier-0; `probe::recording_segments::window_segment` reports it as a new
// field on `CamboxSegment` (REPORTED metric first — not yet gate-enforced pending calibration).
pub mod presentation_cadence;

// #1088 — duplication-masked 50->60 source-cadence detector (pure decision). Given a sequence of
// per-frame CONTENT hashes in recorded order, counts exact consecutive duplicates and classifies
// whether the pattern is the sustained, regularly-spaced duplication of a 5:6 pulldown (a grabber
// padding a 50fps source up to 60 — the #794 hard layer the receiver-side `received=` rate tap is
// structurally blind to) versus the isolated free-running beat / over-rate baselines. No probe
// deps, so it unit-tests Tier-0; the probe-gated `bin/recording-verdict.rs` computes the per-frame
// codec-tolerant MAD-to-predecessor near-duplicate signal (#1166) from the offline recording and
// reports the result REPORT-ONLY (pending calibration).
pub mod dup_cadence;

// #707 EVENT-FORENSICS — per-event residual copy/gap detection (pure decision). Given the same
// per-frame painted-tick data `presentation_cadence`/`painted_tick_gaps` already consume, locates
// SPECIFIC recorded frames as Copy/Gap events (frame index, tick values, wall-clock second, switch-
// schedule offset) so every residual deviation `window_segment` counts gets its own evidence
// bundle, per the user's binding #707 decision ("every residual deviation must have its own
// documented reason"). No probe deps, so it unit-tests Tier-0; `probe::recording_segments::
// window_segment` reports the events as a new field on `CamboxSegment` /
// `SegmentedContinuity`, and `recording-verdict`'s per-box `--extract-partial` flags their
// neighbouring frames for #186 pixel proof.
pub mod residual_events;

// #707 B1 — per-second emit/capture rate ring (pure decision). The 5s `Streaming:` report averages
// fps over the whole window, so a sub-5s EMIT PAUSE (the #707 freeze) can hide in it. This ring
// keeps the last N completed 1-second (emit, capture) buckets so `main.rs` prints a compact
// `emit-1s:` line and WARNs the instant any single second's emit dips below the send floor — the
// box-side prong of #707 B1's freeze discriminator. No probe deps, so it unit-tests Tier-0.
pub mod emit_rate_ring;

// #752 — rate-limit the #707 genlock emit-gate-skip diagnostic. Pure accumulator that coalesces
// the ~10/s per-skip WARN into ONE aggregated line per 5s report window, killing the rsyslogd/
// journald CPU-starvation feedback loop on the 3-core boxes. No probe deps, unit-tests Tier-0.
pub mod emit_skip_log;

// #853 — is a decoded QR payload list evidence of a genuine OPTICAL (non-burn) read, or only the
// easy, always-present digital node burns? No probe deps, so it unit-tests Tier-0;
// `probe::recording::extract_frames_png`'s `sharp_qr_but_flagged_undecodable` self-check calls it
// instead of asking "did ANY QR decode" (guaranteed true on every #853 fleet-wide undecodable
// frame purely from the always-crisp node burns).
pub mod optical_payload_check;

// #855 — parse the shell-side CAMBOX_OFFLINE_ACK / rig-fleet.txt ack format on the Rust side, so
// recording-verdict's all_cambox_av_sync gate can report an acked-offline box EXCLUDED instead of
// judging it UNKNOWN/FAIL on samples it was never going to produce. No probe deps, so it unit
// tests Tier-0.
pub mod offline_ack;

// #881 (via #854/#707) — the permanent, data-calibrated floor for the all-cambox segment
// continuity's optical `undecodable` term (a physical 60Hz temporal-tear artifact of the test
// camera's monitor, not chain loss). No probe deps, so it unit-tests Tier-0;
// `probe::recording_segments::window_segment`/`segment_continuity` only CALL it. LIVE-gating
// again since issue 905 item 3 (the "temporary until 120Hz" premise is dead — 60Hz is permanent).
pub mod burn_hold;
// #1301 — PURE crate-root decision for the CG chain (SongPlayer-originated content): per-hop
// SongPlayer(911014)/cg-OBS(911015) burn-id contiguity + max-hold, mirroring imag_tick_gate +
// reusing burn_hold. REPORT-ONLY (gates_overall_pass()==false) until a real captured cg-OBS frame
// + a green CG_CHAIN run calibrate it LIVE; the probe-gated recording-verdict binary calls it.
pub mod cg_chain_gate;
// #1260 — PURE, dependency-free within-tick "prepare once, reuse" state for the DistroAV QR burn
// filter. The Tier-0 authority the C mirror vendor/distroav/src/burn-tick-cache.hpp is checked
// against; the filter preps + stamps the burn frame_id ONCE per tick so strih's 4K Multiview
// stops re-rendering all 7 burns per MV frame (the #278/#293 budget collapse to 7.5fps).
pub use burn_geom::burn_tick_cache;
// #1122 — PURE, dependency-free E2E recordings retention decision (keep newest-N runs UNION
// younger-than-D-days; delete ONLY files matching the harness's OWN OBS-timestamp allowlist, never
// a generic *.mkv sweep). The canonical spec that scripts/strih-recordings-retention.ps1 (Windows) and
// the --local-sweep bash decision in scripts/strih-recordings-retention.sh (strih-snv) mirror.
pub mod recordings_retention;
// #789 (residual B / criterion 5) — standalone retention decision for the deploy/backup DIRECTORIES
// the fleet deploy leaves behind (dated `<stamp>-789` box-backups + per-sha stage dirs); keep newest
// -N per kind UNION younger-than-D-days, delete ONLY the deploy's OWN naming allowlist (never a
// generic sweep — `previous/`/operator dirs stay protected). Canonical spec that
// scripts/obs-backup-retention.{ps1,sh} mirror.
pub mod obs_backup_retention;
// #768 — REPORT-ONLY cold-cut onset seam: the first ~1s after a program switch to a cambox hidden
// >= 60s (the transition the segmenter's guard discards, so nothing measured it — the blind spot
// that let issue 767 through). Pure crate-root logic (Tier-0), consumed thinly by recording-verdict.
pub mod cold_cut;
pub mod e2e_latency_gate;
// issue 798 (path A) — REPORT-ONLY seam for the imag-leg recording verdict: makes the imag verdict
// flow into overall_pass as a report-only term first (the imag partial reaches the merge 0/76 runs
// today), one-line-flippable to blocking by a follow-up. Pure crate-root logic (Tier-0), consumed
// thinly by recording-verdict.
pub mod imag_leg_gate;
pub mod optical_floor;
// issue 781/1196 — LIVE projection-tap scanout-TEAR gate: pure crate-root classifier (Tier-0) over
// the cam2-optical dual-QR + bottom aux tick-pair span per captured frame, consumed thinly by
// recording-verdict's all-cambox sweep. `gates_overall_pass()` is `true` since #1196 (the known-torn
// run 1700989544 proved the AUX SINGLE-MARK cross-band fires — the primary band is blind, span ≤1);
// the two-term gate (TEAR_FRACTION_CEILING + TEAR_FRAME_COUNT_FLOOR, scoped to Observed single-tile
// windows) folds into overall_pass. One-line disarmable (`gates_overall_pass()` → `false`).
pub mod tear_detect;
// issue 1367 — a cambox window whose captured content is MULTI-SOURCE (tear_detect's multi-path
// fraction over MULTI_PATH_SUSPECT_CEILING, e.g. cam2 filming the strih-snv multiview) is judged by its
// node burn: its copies/gaps, cadence and frozen_leg checks fold report-only, the burn stays blocking.
// Pure crate-root (Tier-0); consumed by recording-verdict's all-cambox sweep.
pub mod multi_source_window;
// issue 1196 — the aux Vernier tick pair's PURE geometry (bottom burn-gap placement + the Tier-0
// no-overlap proofs vs the primary dual-QR / colour column / motion sweep / downstream burn
// overlays). The probe-gated painter (src/probe/qr.rs::blit_aux_tick_bgra) only calls
// `aux_tick_rects` to blit — the colour_scale/motion_sweep seam pattern.
pub mod aux_tick;
// issue 1370 — the node-burn SLOT table (camera capture burn + the four `burn_geom` corners) on a
// W×H frame, pure + Tier-0 like aux_tick/colour_scale. The probe-gated recording decode
// (src/probe/burn_region_decode.rs) crops a missing expected burn's own slot so optical content in
// the #202 bottom tile cannot hide it, and colour_sample pads the same slots. Corners are pinned
// to the shipped burn-geom.hpp by tests/it/burn_regions_cpp_parity_1370.rs; the camera slot and the
// run_id map by probe-gated tests in burn_region_decode.rs.
pub use burn_geom::burn_regions;
// issue 1367 — find a node burn's white quiet-zone box inside its slot crop (pure, Tier-0 beside
// burn_regions). The probe-gated slot recovery decodes that box alone inside a white border when
// the fixed slot crop reads nothing: the crop models the camera burn at 320 px, the writer
// renders it 287 px, and a camera filming an OBS multiview puts QR content in the strips around it.
pub use burn_geom::burn_quiet_zone;
// #1141 — head-end OPTICAL blur/shutter preflight: pure crate-root classifier (Tier-0) over
// the running service's `rough=` capture telemetry, consumed by scripts/lib/optical-preflight.sh.
pub mod optical_preflight;
// issue 1118 — REPORT-ONLY leg schema-degrade seam: a schema-mismatched imag partial DEGRADES
// (drop the leg, verdict from strih+stream) instead of the fatal `load(path)?` killing the
// whole merge. Pure crate-root decision (Tier-0), consumed thinly by recording-verdict::run_merge.
pub mod partial_schema_gate;

// issue 1033 — the ALL-CAMBOX cross-camera DELIVERY-latency spread gate: REPORT-ONLY today (the
// fleet data is not tight-green — cam1's delivery lottery), one-line-flippable to blocking by a
// follow-up. Pure crate-root logic (Tier-0), consumed thinly by recording-verdict; reuses the
// switch_latency SPREAD_THRESHOLD_MS bound (24 ms since issue 1120; no new constant).
pub mod delivery_spread_gate;

// issue 1247 — per-camera "own digital burn absent" REPORT-ONLY seam: under the ALL-CAMBOX sweep a
// SINGLE scheduled cam whose OWN digital burn is entirely absent (its leg served by production, no
// burn — the issue-1246 deadman symptom) slipped past the #133 all-absent WARN. Pure crate-root
// decision (Tier-0, serde-free), consumed thinly by recording-verdict; `gates_overall_pass()` is
// `false` (redundant with the LIVE [7b/8] run-integrity check), one-line-flippable to blocking.
pub mod own_burn_absent;

// #889 (user decision on #883, 2026-07-30) — the per-cambox-window `copies`/`gaps` terms become
// REPORT-ONLY (still computed, still printed, no longer fail the window/run). No probe deps, so
// it unit-tests Tier-0; `probe::recording_segments::window_segment` calls this and wires the
// result onto `CamboxSegment`. TEMPORARY, restore-gated on #883 item 4 + two clean strict runs.
pub mod window_gate;

// #930 (2026-08-01) — lipsync cross-validation gate: does SyncNet's neural offset (a real
// talking-face clip, `scripts/av_sync_measure.py`'s #917 engine) agree with the QR/QPSK
// `--av-sync` offset from a paired TEST-mode run? No probe deps, so it unit-tests Tier-0;
// `src/bin/recording-verdict.rs`'s `run_av_sync` (`--av-sync` mode) is the sole caller.
pub mod lipsync_cross_check;

// Issue 1430 -- the raw luma levels of the captured YUYV frame (p1 / p99 and the share outside
// the limited 16-235 range), logged as `capture luma:` beside the `capture chroma:` line so a
// full-range grabber read as limited range shows in the journal. Std-only.
pub mod luma_levels;

/// vstack#190: whether the camera is set to a rate that the rig can use.
pub mod camera_rate;

// #893 (2026-07-30) — the "at least one ACTIVE camera sits at the phase-sync floor" gate term.
// No probe deps, so it unit-tests Tier-0; the `phase-sync-active-floor-gate` CLI binary
// (src/bin/) reads live pins over OBS WS and hands them in.
pub mod phase_sync_active_floor;

// #903 — the boundary TOLERANCE for confirming a backward burn-id jump crosses a
// `--switch-schedule` program-switch boundary, when the exact-instant `raw_window_index` equality
// test alone cannot see it (clock disagreement between dev1 and the painter, bounded only by the
// #326 gate's 200ms guarantee). No probe deps, so it unit-tests Tier-0;
// `probe::burn_contiguity::burn_contiguity_in_window_with_step_and_schedule` calls it.
pub mod window_boundary_tolerance;

// #804 (epic #800 A/V-desync endgame round) — ASRC bench harness: two independent free-running
// clock domains simulated deterministically, with the TDD RED/GREEN gate #803's real ASRC (a
// per-source rate estimator + libswresample soft compensation in the vendored libobs) must
// satisfy. No probe deps, so it unit-tests Tier-0 on a plain CI/bench machine — no rig required.
pub mod asrc_bench;

// #806 (epic #800 A/V-desync endgame round) — the outer-loop guard: a slow, SyncNet-driven
// feedback loop correcting #803's inner ASRC servo's own long-term residual. Pure/Tier-0, mirrors
// the asrc_bench.rs pattern; see the module's own doc comment for the root cause + design.
pub mod asrc_outer_loop;

// #929 — pure-Rust mirror of audio_resampler_set_compensation_ppm()'s ppm->sample_delta integer
// rounding, pinning the compensation-quantization threshold discovered while measuring #929's
// ASRC resampling-quality A/B (scripts/asrc-quality-bench/). Pure/Tier-0, no probe deps; see the
// module's own doc comment for what it documents and why (also feeds the #1016 follow-up).
pub mod asrc_compensation_quantization;

// #945 — capture/emit-thread WEDGE self-watchdog: the pure decision for whether the capture
// loop's blocking V4L2 dequeue has gone stale long enough to treat the loop as provably dead.
// No probe deps, so it unit-tests Tier-0; `src/main.rs`'s capture loop + a dedicated watchdog
// thread call into it.
// Issue 1487: lives in vstack's av-capture.
pub use av_capture::capture_wedge;

// #944 — emit/output-liveness self-watchdog: the pure decision + message for whether the NDI
// output has gone frozen (the capture thread's blocking dequeue is still returning, but no good
// frame has been emitted for the threshold). The emit-side sibling of `capture_wedge` (#945); no
// probe deps, so it unit-tests Tier-0. `src/main.rs`'s capture loop stamps the emit heartbeat and
// the #945 watchdog thread polls this decision.
/// vstack#106: the cameraman HDMI preview's state on video.json.
pub mod display_status;
pub mod emit_freeze;
pub mod first_open;
/// vstack#114: the newest frames for another process on the box (autofocus).
#[cfg(target_os = "linux")]
pub mod frame_tap_feed;
/// vstack#154: nstack, our own library, for the camera's NDI and for the operator's monitor.
#[cfg(target_os = "linux")]
pub mod ndi_library_choice;
/// vstack#173: the camera's NDI output on or off while it runs.
pub mod ndi_output;
/// vstack#97 item 5: the production NDI send on its own thread.
pub mod ndi_send_thread;
/// vstack#154: a start that may hang or crash, under a mark on the disk.
#[cfg(target_os = "linux")]
pub use av_ndi::start_mark;

// #936 — painter WEDGE self-watchdog: the pure decision + message for whether the KMS/DRM painter
// loop's blocking present() call has gone stale long enough to treat it as provably wedged (a
// SIGTERM/SIGKILL-immune kernel-level D-state hang, the same failure class #945 root-caused on
// the capture side three days earlier). No probe deps (reuses capture_wedge's generic threshold
// math), so it unit-tests Tier-0; `src/probe/run.rs`'s `run_paint_only`/`run` + a dedicated
// watchdog thread call into it, and `src/probe/painter.rs`'s `run_painter` writes the heartbeat.
pub mod painter_wedge;

#[cfg(feature = "probe")]
pub mod probe;

// #828 — no-capture-device startup handling: the PURE slow-retry loop decision (probe + backoff
// sleep) for a box whose USB grabber is absent, so it settles into a quiet, clearly-logged retry
// instead of a ~3 s restart storm and auto-recovers on (re-)plug. No probe deps, so it unit-tests
// Tier-0; `src/main.rs`'s auto-detect branch injects the real `config::find_capture_device_opt`
// probe + `std::thread::sleep`.
pub mod no_device;
