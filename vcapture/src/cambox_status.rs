//! vstack#91 -- the capture program's own health on dcontroller's rig-service contract v2
//! (`GET :8896/api/status`, camera-box#1600), beside `/video.json` on the same server
//! ([`crate::cambox_video_http`]).
//!
//! Judged from one snapshot of the counters the capture loop already folds in
//! ([`crate::cambox_video_stats`]): the newest 5-s window's time, rate and luma, the negotiated
//! format, the NDI emit count and the JPEG XS link. No new thread, no state, nothing on the
//! capture path. Rates of loss stay in `/video.json` (they need a window per reader).

use crate::cambox_video_stats::{CounterSnapshot, JxsQuality, NodeMeta};
use rig_service::{Machine, PowerState};
use serde_json::{json, Value};

/// The contract's path on the video server's port.
pub const PATH: &str = "/api/status";

/// The `app` the status names (vstack#72: the capture program is vcapture, owner 18.12.2026).
pub const APP: &str = "vcapture";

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

/// The health and its problems for one snapshot: every problem listed, the worst one sets the
/// health. Only the NEWEST windows count, timed on the counters' monotonic clock
/// (`CounterSnapshot::now_mono_ms`, 0 = the run's start): a sender that stops after a good hour,
/// or a stepped wall clock, must change or keep the verdict as it really is.
pub fn judge(meta: &NodeMeta, s: &CounterSnapshot) -> (Health, Vec<String>) {
    let mut found: Vec<(Health, String)> = Vec::new();
    let now = s.now_mono_ms;
    // the run's own age: a camera switched on again has the grace anew (vstack#134)
    let age = now.saturating_sub(s.capture_since_mono_ms);
    match s.window_mono_ms {
        None if age <= STATUS_GRACE_MS => found.push((
            Health::Warn,
            "the capture is starting: no 5-s window yet".to_string(),
        )),
        None => found.push((
            Health::Bad,
            format!(
                "the capture delivered no 5-s window in {} s since the start",
                age / 1000
            ),
        )),
        Some(at) if now.saturating_sub(at) > WINDOW_STALE_MS => found.push((
            Health::Bad,
            format!(
                "the capture stopped: its newest window ended {} s ago",
                now.saturating_sub(at) / 1000
            ),
        )),
        Some(_) => judge_window(meta, s, &mut found),
    }
    for (whose, library) in [
        ("NDI library", &s.ndi_library),
        ("NDI library of the monitor", &s.monitor_library),
    ] {
        if let (_, Some(why)) = library {
            found.push((Health::Warn, format!("{whose}: {why}")));
        }
    }
    match &meta.jxs_target {
        Some(target) => judge_jxs(target, s, &mut found),
        None if s.ndi_off => found.push((
            Health::Warn,
            "the NDI output is off and no JPEG XS receiver is set: the picture goes nowhere"
                .to_string(),
        )),
        None => {}
    }
    let health = found.iter().map(|(h, _)| *h).max().unwrap_or(Health::Ok);
    (health, found.into_iter().map(|(_, p)| p).collect())
}

/// The newest capture window, fresh: its rate, its picture, its NDI send. Inside the grace a slow
/// rate or an NDI that has not sent yet only warns: the first window's clock starts before the
/// device streams, and the NDI sender may still be warming up (the #944 emit watchdog waits for the
/// first emit too).
fn judge_window(meta: &NodeMeta, s: &CounterSnapshot, found: &mut Vec<(Health, String)>) {
    let worst = if s.now_mono_ms.saturating_sub(s.capture_since_mono_ms) <= STATUS_GRACE_MS {
        Health::Warn
    } else {
        Health::Bad
    };
    match (s.window_fps_milli, s.capture_fps_milli) {
        (Some(got), Some(want)) if want > 0 => {
            let share = got as f64 / want as f64;
            let health = if share < RATE_WARN {
                Some(worst)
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
        (Some(got), _) => found.push((
            Health::Warn,
            format!(
                "the capture runs at {:.2} fps with no negotiated rate to judge it by",
                got as f64 / 1000.0
            ),
        )),
        (None, _) => {}
    }
    // the camera is at fault, not the capture: a camera at 50 is captured at the 50 its card
    // negotiated (vstack#190)
    if let Some(got) = s.window_fps_milli.filter(|_| s.camera_rate_wrong) {
        found.push((
            Health::Bad,
            crate::camera_rate::sentence(got as f64 / 1000.0),
        ));
    }
    if let Some(p99) = s.window_luma_p99 {
        if crate::luma_levels::is_black(p99.min(u64::from(u8::MAX)) as u8) {
            found.push((
                Health::Bad,
                format!("the picture is black (luma p99 {p99})"),
            ));
        }
    }
    if let (Some(captured), Some(0)) = (s.window_captured, s.window_sent) {
        if captured > 0 {
            found.push((
                worst,
                format!(
                    "{captured} frames captured in the newest window, none sent to NDI as {}",
                    meta.ndi_name
                ),
            ));
        }
    }
}

/// The JPEG XS link to `target`: up within the grace, and its newest window fresh and not empty.
fn judge_jxs(target: &str, s: &CounterSnapshot, found: &mut Vec<(Health, String)>) {
    let now = s.now_mono_ms;
    // the link's own age: a target changed at run time has the grace anew (vstack#126)
    let age = now.saturating_sub(s.jxs_since_mono_ms);
    if s.jxs_connected_at_ms.is_none() {
        if age > STATUS_GRACE_MS {
            found.push((
                Health::Warn,
                format!("the JPEG XS link to {target} is not up"),
            ));
        }
        return;
    }
    match (s.jxs_window_mono_ms, s.jxs_window_frames) {
        (Some(at), _) if now.saturating_sub(at) > WINDOW_STALE_MS => found.push((
            Health::Warn,
            format!(
                "the JPEG XS sender to {target} stopped: its newest window is {} s old",
                now.saturating_sub(at) / 1000
            ),
        )),
        (Some(_), Some(0)) => found.push((
            Health::Warn,
            format!("the JPEG XS link to {target} sent no frame in its newest window"),
        )),
        (None, _) if age > STATUS_GRACE_MS => found.push((
            Health::Warn,
            format!("the JPEG XS link to {target} is up but reports no window"),
        )),
        _ => {}
    }
}

/// vstack#98 (contract v2 §1.6): the JPEG XS link this node sends, as one `links` entry, `None`
/// without a link. `to` is the receiving machine's rig name (the config's `jxs.name`).
/// `detail` reads `<bpp> bpp (cap <n>|auto|auto, <step-down reason>|fixed) · <fps> fps · lost
/// <n>/<w> s` from the newest send window. Bad when it carries no picture (not up after the
/// grace, stopped, a window of no frame): then the detail names only the last bpp and no quality
/// is claimed. Warn while it starts, when the window has slices the receiver lost, frames it
/// decoded late or frames the sender dropped, or when the receiver's cap holds an automatic link
/// at its bpp (a fixed sender ignoring a lower cap is named too). These quality warnings stay on
/// the link: the node's own health judges only whether the link runs ([`judge`]). An automatic
/// step down is no warning while nothing is lost (vstack#112, owner 18.12.2026): the detail names
/// its reason.
pub fn jxs_link(meta: &NodeMeta, s: &CounterSnapshot) -> Option<Value> {
    let target = meta.jxs_target.as_ref()?;
    // dcontroller's map matches `to` by name: the receiver's rig name, else the target's host
    // (which matches nothing there, so the link says its name is missing)
    let to = meta.jxs_target_name.as_deref().unwrap_or_else(|| {
        target
            .rsplit_once(':')
            .map_or(target.as_str(), |(host, _)| host)
    });
    let mut found = Vec::new();
    judge_jxs(target, s, &mut found);
    let q = s.jxs_quality;
    let (health, problems, detail) = if !found.is_empty() {
        let detail = match q {
            Some(q) => format!("no picture · last {} bpp", q.bpp),
            None => "no picture".to_string(),
        };
        (
            Health::Bad,
            found.into_iter().map(|(_, p)| p).collect(),
            detail,
        )
    } else {
        match q {
            None => (
                Health::Warn,
                vec![format!("the JPEG XS link to {to} is starting")],
                "no window yet".to_string(),
            ),
            Some(q) => {
                let mut warns = link_warnings(&q);
                if meta.jxs_target_name.is_none() {
                    warns.push(
                        "the receiving machine's name is not set (jxs.name in /api/config)"
                            .to_string(),
                    );
                }
                let health = if warns.is_empty() {
                    Health::Ok
                } else {
                    Health::Warn
                };
                (health, warns, jxs_detail(&q))
            }
        }
    };
    Some(json!({
        "id": "jxs",
        "to": to,
        "kind": "jpeg-xs",
        "direction": "up",
        "health": health.name(),
        "problems": problems,
        "detail": detail,
    }))
}

/// The receiver's cap holds an automatic link at its bpp (a cap above it limits nothing).
fn capped(q: &JxsQuality) -> Option<u32> {
    (q.auto && q.cap > 0 && q.bpp >= q.cap).then_some(q.cap)
}

/// A running link's quality warnings.
fn link_warnings(q: &JxsQuality) -> Vec<String> {
    let mut warns = Vec::new();
    if let Some(lost) = q.lost.filter(|l| *l > 0) {
        warns.push(format!(
            "the receiver lost {lost} slices in the last window"
        ));
    }
    if q.dropped > 0 {
        warns.push(format!(
            "the sender dropped {} frames in the last window",
            q.dropped
        ));
    }
    if q.late > 0 {
        warns.push(format!(
            "the receiver decoded {} frames late in the last window",
            q.late
        ));
    }
    if let Some(cap) = capped(q) {
        warns.push(format!("the receiver caps the link at {cap} bpp"));
    } else if !q.auto && q.cap > 0 && q.bpp > q.cap {
        warns.push(format!(
            "the receiver asks for at most {} bpp, the fixed sender sends {}",
            q.cap, q.bpp
        ));
    }
    warns
}

/// A running link's one-line quality.
fn jxs_detail(q: &JxsQuality) -> String {
    let mode = match (capped(q), q.auto, q.stepped_down) {
        (Some(cap), _, _) => format!("cap {cap}"),
        (None, true, Some(why)) => format!("auto, {why}"),
        (None, true, None) => "auto".to_string(),
        (None, false, _) => "fixed".to_string(),
    };
    let fps = q
        .fps_milli
        .map_or("-".to_string(), |m| format!("{:.1}", m as f64 / 1000.0));
    let lost = q.lost.map_or("-".to_string(), |l| l.to_string());
    let window_s = (q.window_ms + 500) / 1000;
    format!(
        "{} bpp ({mode}) · {fps} fps · lost {lost}/{window_s} s",
        q.bpp
    )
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

/// The status document: the contract's fields, judged from the snapshot. A refused machine file
/// warns. An `off` camera that is fine is ok: no frame is no fault, and it holds no link.
pub fn render_status(
    meta: &NodeMeta,
    s: &CounterSnapshot,
    machine: (Option<Machine>, Option<String>),
    state: PowerState,
) -> Value {
    let (mut health, mut problems, link) = match state {
        PowerState::On => {
            let (health, problems) = judge(meta, s);
            (health, problems, jxs_link(meta, s))
        }
        PowerState::Off => (Health::Ok, Vec::new(), None),
    };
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
        "state": state,
        "switchable": true,
        "node": meta.node,
        // vstack#173: false = switched off by the config, no fault
        "ndi_output": !s.ndi_off,
        "ndi_library": s.ndi_library.0.filter(|_| state == PowerState::On),
        "ndi_monitor_library": s.monitor_library.0.filter(|_| state == PowerState::On),
        "links": link.into_iter().collect::<Vec<_>>(),
    })
}

/// vstack#126: where the settings the node runs on came from (`config_source`: `saved` over the
/// API, or the box's own `drop-in`) and why a saved file or the drop-in's target was refused
/// or will not outlive a reboot (`config_error`, a warning).
fn add_config(doc: &mut Value, source: &str, error: Option<&str>) {
    doc["config_source"] = json!(source);
    doc["config_error"] = json!(error);
    if let Some(e) = error {
        warn(doc, format!("the camera's settings: {e}"));
    }
}

/// Add a problem that makes an ok node warn.
fn warn(doc: &mut Value, problem: String) {
    if doc["health"] == Health::Ok.name() {
        doc["health"] = json!(Health::Warn.name());
    }
    if let Some(problems) = doc["problems"].as_array_mut() {
        problems.push(json!(problem));
    }
}

/// The body of each path the `:8896` server answers: `/video.json` and [`PATH`], both from the
/// same snapshot; `None` = 404. The machine file is read per status request (mediabox may write
/// it after the start). `config` = where the node's settings came from and what is wrong with them
/// ([`add_config`]). `power` = the camera's on/off and what is wrong with the saved one.
pub fn render_route(
    path: &str,
    meta: &NodeMeta,
    s: &CounterSnapshot,
    now_unix_ms: u64,
    machine_file: &std::path::Path,
    config: Option<(&str, Option<&str>)>,
    power: (PowerState, Option<&str>),
) -> Option<String> {
    if path == crate::cambox_video_stats::PATH {
        Some(crate::cambox_video_stats::render_json(meta, s, now_unix_ms).to_string())
    } else if path == PATH {
        let mut doc = render_status(meta, s, read_machine(machine_file), power.0);
        if let Some((source, error)) = config {
            add_config(&mut doc, source, error);
        }
        doc["state_error"] = json!(power.1);
        if let Some(e) = power.1 {
            warn(&mut doc, format!("on/off state: {e}"));
        }
        Some(doc.to_string())
    } else {
        None
    }
}
