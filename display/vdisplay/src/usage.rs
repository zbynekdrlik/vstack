//! The page's usage log on the service's side (vstack#66, fleet rule airuleset#1450): the store
//! behind `POST /api/ui-usage` and `GET /api/ui-usage/summary`. The rules (the wire, the bounds,
//! the per-day counts, the summary) are `vdisplay_config::usage`'s; this keeps the log in one
//! file (`--usage`, default [`DEFAULT_PATH`]), written atomically after each accepted batch.

use crate::api::AppState;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use std::path::{Path, PathBuf};
use vdisplay_config::usage::{parse_batch, parse_days, UsageLog};

/// Where the unit keeps the log (`StateDirectory=vdisplay`).
pub const DEFAULT_PATH: &str = "/var/lib/vdisplay/ui-usage.json";

/// The log and its file. One batch at a time: the file always holds a whole log.
pub struct UsageStore {
    path: PathBuf,
    log: tokio::sync::Mutex<UsageLog>,
    /// Why nothing is saved until a restart: the file there could not be read and could not be
    /// moved aside, so a save would replace a log this process never read.
    frozen: Option<String>,
}

/// Now, ms since the epoch.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Where an unreadable log found at `at_ms` is moved (`<path>.<at_ms>.bad`): a later one never
/// replaces an earlier one.
pub fn bad_path(path: &Path, at_ms: i64) -> PathBuf {
    let mut bad = path.as_os_str().to_owned();
    bad.push(format!(".{at_ms}.bad"));
    PathBuf::from(bad)
}

impl UsageStore {
    /// The log in `path`: none yet = an empty one. One that is not a usage log is moved aside to
    /// [`bad_path`] (kept for a look) and the log starts empty. One that cannot be read (or moved
    /// aside) is never overwritten: the log starts empty and nothing is saved until a restart
    /// (each batch then answers 500 with why). Statistics never stop the service.
    pub fn open(path: PathBuf) -> Self {
        let mut frozen = None;
        let log = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<UsageLog>(&bytes) {
                Ok(log) => {
                    tracing::info!(
                        "usage: {} read, {} controls",
                        path.display(),
                        log.controls.len()
                    );
                    log
                }
                Err(e) => {
                    let bad = bad_path(&path, now_ms());
                    match std::fs::rename(&path, &bad) {
                        Ok(()) => tracing::warn!(
                            "usage: {} is not a usage log ({e}); moved to {}, starting empty",
                            path.display(),
                            bad.display()
                        ),
                        Err(m) => {
                            frozen = Some(format!(
                                "{} is not a usage log ({e}) and could not be moved to {} ({m}); \
                                 nothing is saved until a restart",
                                path.display(),
                                bad.display()
                            ));
                        }
                    }
                    UsageLog::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!("usage: no log at {} yet, starting empty", path.display());
                UsageLog::default()
            }
            Err(e) => {
                frozen = Some(format!(
                    "{} cannot be read ({e}); nothing is saved until a restart",
                    path.display()
                ));
                UsageLog::default()
            }
        };
        if let Some(why) = &frozen {
            tracing::warn!("usage: {why}");
        }
        Self {
            path,
            log: tokio::sync::Mutex::new(log),
            frozen,
        }
    }

    /// The log as it is now.
    pub async fn log(&self) -> UsageLog {
        self.log.lock().await.clone()
    }
}

/// `POST /api/ui-usage`: a batch from the page, whatever its content type (a beacon is
/// `text/plain`). Taken = pruned, recorded and saved; the answer counts what was recorded and
/// dropped. A refused batch changes nothing (400). A failed or frozen save keeps the events in
/// memory and answers 500 (a later batch saves them, once the file can be written).
pub async fn ingest(State(s): State<AppState>, body: Bytes) -> Response {
    let now = now_ms();
    let batch = match parse_batch(&body, now) {
        Ok(b) => b,
        Err(refusal) => {
            return crate::api::error(StatusCode::BAD_REQUEST, refusal.to_string());
        }
    };
    if batch.events.is_empty() {
        // nothing left to record (none sent, or all older than the log keeps): no write
        return Json(vdisplay_config::usage::Recorded::default()).into_response();
    }
    let store = &s.usage;
    let mut log = store.log.lock().await;
    // keys no longer kept free their slots before the batch takes any
    log.prune(now);
    let done = log.record(&batch);
    tracing::info!(
        "usage: {} events recorded, {} dropped (control bound), {} controls kept",
        done.recorded,
        done.dropped,
        log.controls.len()
    );
    if let Some(why) = &store.frozen {
        return crate::api::error(StatusCode::INTERNAL_SERVER_ERROR, format!("usage: {why}"));
    }
    let text = serde_json::to_vec(&*log).expect("a usage log always serializes");
    if let Err(e) = crate::api::write_atomic(&store.path, &text).await {
        return crate::api::error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("usage: saving {}: {e}", store.path.display()),
        );
    }
    Json(done).into_response()
}

/// `GET /api/ui-usage/summary?days=N`: per control the count, the days used, the first and the
/// last use over the last N days (default 400); a `days` that is not a whole number from 1 to
/// 400 is refused (400 Bad Request).
pub async fn summary(
    State(s): State<AppState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let days = match parse_days(q.get("days").map(String::as_str)) {
        Ok(d) => d,
        Err(refusal) => return crate::api::error(StatusCode::BAD_REQUEST, refusal.to_string()),
    };
    Json(s.usage.log.lock().await.summary(now_ms(), days)).into_response()
}
