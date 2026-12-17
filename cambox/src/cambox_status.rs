//! vstack#91 -- the capture program's own health on dcontroller's rig-service contract v2
//! (`GET :8896/api/status`, camera-box#1600), beside `/video.json` on the same server
//! ([`crate::cambox_video_http`]).
//!
//! Judged from one snapshot of the counters the capture loop already folds in
//! ([`crate::cambox_video_stats`]): the newest 5-s window's time, rate and luma, the negotiated
//! format, the NDI emit count and the JPEG XS link. No new thread, no state, nothing on the
//! capture path. Rates of loss stay in `/video.json` (they need a window per reader).

use crate::cambox_video_stats::{CounterSnapshot, NodeMeta};
use rig_service::Machine;
use serde_json::{json, Value};

/// The contract's path on the video server's port.
pub const PATH: &str = "/api/status";

/// The `app` the status names.
pub const APP: &str = "camera-box";

/// How long after the start the first capture window may take before its absence is `bad`.
pub const STATUS_GRACE_MS: u64 = 15_000;

/// How old the newest capture window may be (windows end every 5 s) before the capture counts
/// as stopped.
pub const WINDOW_STALE_MS: u64 = 15_000;

/// The share of the negotiated rate a window must reach to be `ok` ...
pub const RATE_OK: f64 = 0.95;

/// ... and to be only `warn` (below it the capture is `bad`).
pub const RATE_WARN: f64 = 0.5;

/// The contract's three verdicts, worst last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Ok,
    Warn,
    Bad,
}

impl Health {
    pub fn name(self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Warn => "warn",
            Health::Bad => "bad",
        }
    }
}

/// The health and its problems for one snapshot at `now_ms` (unix ms): every problem listed, the
/// worst one sets the health.
pub fn judge(meta: &NodeMeta, s: &CounterSnapshot) -> (Health, Vec<String>) {
    let now_ms = meta.run_start_unix_ms + s.now_mono_ms;
    let mut found: Vec<(Health, String)> = Vec::new();
    let up_ms = now_ms.saturating_sub(meta.run_start_unix_ms);
    match s.window_at_ms {
        None if up_ms <= STATUS_GRACE_MS => found.push((
            Health::Warn,
            "the capture is starting: no 5-s window yet".to_string(),
        )),
        None => found.push((
            Health::Bad,
            format!(
                "the capture delivered no 5-s window in {} s since the start",
                up_ms / 1000
            ),
        )),
        Some(at) if now_ms.saturating_sub(at) > WINDOW_STALE_MS => found.push((
            Health::Bad,
            format!(
                "the capture stopped: its newest window ended {} s ago",
                now_ms.saturating_sub(at) / 1000
            ),
        )),
        Some(_) => {
            if let (Some(got), Some(want)) = (s.window_fps_milli, s.capture_fps_milli) {
                let share = got as f64 / want.max(1) as f64;
                let health = if share < RATE_WARN {
                    Some(Health::Bad)
                } else if share < RATE_OK {
                    Some(Health::Warn)
                } else {
                    None
                };
                if let Some(h) = health {
                    found.push((
                        h,
                        format!(
                            "the capture runs at {:.2} fps of the {:.2} negotiated",
                            got as f64 / 1000.0,
                            want as f64 / 1000.0
                        ),
                    ));
                }
            }
            if let Some(p99) = s.window_luma_p99 {
                if crate::luma_levels::is_black(p99.min(u64::from(u8::MAX)) as u8) {
                    found.push((
                        Health::Bad,
                        format!("the picture is black (luma p99 {p99})"),
                    ));
                }
            }
            if s.capture_frames > 0 && s.emit_frames == 0 {
                found.push((
                    Health::Bad,
                    format!(
                        "{} frames captured, none sent to NDI as {}",
                        s.capture_frames, meta.ndi_name
                    ),
                ));
            }
        }
    }
    if let Some(target) = &meta.jxs_target {
        if s.jxs_connected_at_ms.is_none() && up_ms > STATUS_GRACE_MS {
            found.push((
                Health::Warn,
                format!("the JPEG XS link to {target} is not up"),
            ));
        }
    }
    let health = found.iter().map(|(h, _)| *h).max().unwrap_or(Health::Ok);
    (health, found.into_iter().map(|(_, p)| p).collect())
}

/// The machine identity file: `(machine, error)`; a missing file is neither (§7: dcontroller
/// then groups the node by its address).
pub fn read_machine(path: &std::path::Path) -> (Option<Machine>, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => match rig_service::machine_from_json(&text) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
        Err(e) => (None, Some(format!("{}: {e}", path.display()))),
    }
}

/// The status document: the contract's fields, judged at `now_ms`. A refused machine file warns.
/// `switchable: false`: the capture is camera-box's systemd unit, never switched by this API.
pub fn render_status(
    meta: &NodeMeta,
    s: &CounterSnapshot,
    machine: (Option<Machine>, Option<String>),
) -> Value {
    let (mut health, mut problems) = judge(meta, s);
    let (machine, machine_error) = machine;
    if let Some(e) = &machine_error {
        health = health.max(Health::Warn);
        problems.push(format!("the machine identity is unreadable: {e}"));
    }
    json!({
        "app": APP,
        "version": meta.version,
        "run_id": meta.run_id,
        "health": health.name(),
        "problems": problems,
        "contract": rig_service::CONTRACT,
        "machine": machine,
        "machine_error": machine_error,
        "state": "on",
        "switchable": false,
        "node": meta.node,
    })
}

/// The body of each path the `:8896` server answers: `/video.json` and [`PATH`], both from the
/// same snapshot; `None` = 404. The machine file is read per status request (mediabox may write
/// it after the start).
pub fn render_route(
    path: &str,
    meta: &NodeMeta,
    s: &CounterSnapshot,
    now_ms: u64,
    machine_file: &std::path::Path,
) -> Option<String> {
    if path == crate::cambox_video_stats::PATH {
        Some(crate::cambox_video_stats::render_json(meta, s, now_ms).to_string())
    } else if path == PATH {
        Some(render_status(meta, s, read_machine(machine_file)).to_string())
    } else {
        None
    }
}
