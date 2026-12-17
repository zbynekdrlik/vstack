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

/// The health and its problems for one snapshot at `now_ms` (unix ms).
pub fn judge(_meta: &NodeMeta, _s: &CounterSnapshot, _now_ms: u64) -> (Health, Vec<String>) {
    (Health::Ok, Vec::new())
}

/// The machine identity file: `(machine, error)`; a missing file is neither.
pub fn read_machine(_path: &std::path::Path) -> (Option<Machine>, Option<String>) {
    (None, None)
}

/// The status document: the contract's fields, judged at `now_ms`.
pub fn render_status(
    _meta: &NodeMeta,
    _s: &CounterSnapshot,
    _now_ms: u64,
    _machine: (Option<Machine>, Option<String>),
) -> Value {
    json!({})
}

/// The body of each path the `:8896` server answers: `/video.json` and [`PATH`], both from the
/// same snapshot; `None` = 404.
pub fn render_route(
    path: &str,
    meta: &NodeMeta,
    s: &CounterSnapshot,
    now_ms: u64,
    _machine_file: &std::path::Path,
) -> Option<String> {
    (path == crate::cambox_video_stats::PATH)
        .then(|| crate::cambox_video_stats::render_json(meta, s, now_ms).to_string())
}
