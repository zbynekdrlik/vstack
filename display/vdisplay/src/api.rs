//! The HTTP API (vstack#51, the house service stack): `GET /api/status`, `GET`/`PUT /api/config`
//! (validated, saved, applied live through a watch channel), and `/api/ws`, the status once a
//! second for a live view. dcontroller picks sources through it.

use crate::config::Config;
use crate::counters::{Counters, Rates, Totals};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

/// How often the rates are taken and the WebSocket sends.
pub const STATUS_PERIOD: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub struct AppState {
    pub config: watch::Sender<Config>,
    pub config_path: PathBuf,
    pub counters: Arc<Counters>,
    pub rates: Arc<Mutex<Rates>>,
    /// One PUT at a time: the saved file and the live config are always the same one.
    pub put_lock: Arc<tokio::sync::Mutex<()>>,
    /// Why the config file was refused at start (the service then runs on the defaults until a
    /// valid config is PUT); `None` once one is.
    pub config_error: Arc<Mutex<Option<String>>>,
    /// Cleared at shutdown: an open /api/ws ends, so the HTTP drain never waits on it.
    pub running: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub app: &'static str,
    pub version: &'static str,
    pub config: Config,
    pub config_error: Option<String>,
    pub ndi_connected: bool,
    pub totals: Totals,
    pub rates: Rates,
    pub av_offset_ms: f64,
    pub limiter_reduction_db: f64,
}

impl AppState {
    pub fn status(&self) -> Status {
        let c = &self.counters;
        Status {
            app: "vdisplay",
            version: env!("CARGO_PKG_VERSION"),
            config: self.config.borrow().clone(),
            config_error: self
                .config_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            ndi_connected: c.ndi_connected.load(Ordering::Relaxed),
            totals: c.totals(),
            rates: *self.rates.lock().unwrap_or_else(|e| e.into_inner()),
            av_offset_ms: c.av_offset_us.load(Ordering::Relaxed) as f64 / 1000.0,
            limiter_reduction_db: c.limiter_reduction_mdb.load(Ordering::Relaxed) as f64 / 1000.0,
        }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/status", get(get_status))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/ws", get(ws))
        .with_state(state)
}

async fn get_status(State(s): State<AppState>) -> Json<Status> {
    Json(s.status())
}

async fn get_config(State(s): State<AppState>) -> Json<Config> {
    Json(s.config.borrow().clone())
}

#[derive(Serialize)]
struct ApiError {
    error: String,
}

fn error(code: StatusCode, msg: String) -> Response {
    tracing::warn!("api: {msg}");
    (code, Json(ApiError { error: msg })).into_response()
}

/// Replace the whole config: validate, save (temp file + rename, so a crash never leaves half a
/// file), then apply. A refused config changes nothing.
async fn put_config(State(s): State<AppState>, body: String) -> Response {
    let cfg = match Config::from_json(&body) {
        Ok(c) => c,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let _one_at_a_time = s.put_lock.lock().await;
    if let Err(e) = save(&s.config_path, &cfg).await {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("config not saved to {}: {e}", s.config_path.display()),
        );
    }
    tracing::info!(
        "api: config replaced and saved to {}",
        s.config_path.display()
    );
    s.config.send_replace(cfg.clone());
    *s.config_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    Json(cfg).into_response()
}

/// Write a config file atomically: a temp file, flushed to disk, renamed over the old one.
pub async fn save(path: &std::path::Path, cfg: &Config) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let written = async {
        let mut f = tokio::fs::File::create(&tmp).await?;
        f.write_all(cfg.to_json().as_bytes()).await?;
        f.sync_all().await?;
        drop(f);
        tokio::fs::rename(&tmp, path).await
    }
    .await;
    if let Err(e) = written {
        // Leave no half-written temp file behind (the next PUT would overwrite it anyway).
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    // The rename is durable only once its directory is. Best effort: the file is already
    // replaced, so a failed directory sync must not report the save as failed.
    let dir = config_dir(path);
    let synced = async { tokio::fs::File::open(dir).await?.sync_all().await }.await;
    if let Err(e) = synced {
        tracing::warn!(
            "api: config saved, its directory {} not synced: {e}",
            dir.display()
        );
    }
    Ok(())
}

/// The directory a config file lives in (`.` for a bare file name).
pub fn config_dir(path: &std::path::Path) -> &std::path::Path {
    match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => std::path::Path::new("."),
    }
}

async fn ws(State(s): State<AppState>, up: WebSocketUpgrade) -> Response {
    up.on_upgrade(move |socket| send_status(socket, s))
}

async fn send_status(mut socket: WebSocket, s: AppState) {
    let mut tick = tokio::time::interval(STATUS_PERIOD);
    loop {
        tick.tick().await;
        if !s.running.load(Ordering::Relaxed) {
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
        let text = serde_json::to_string(&s.status()).expect("a status always serializes");
        if socket.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
}

/// Take the rates once a period, for the status (runs until the runtime stops).
pub async fn run_rates(counters: Arc<Counters>, rates: Arc<Mutex<Rates>>) {
    let mut tick = tokio::time::interval(STATUS_PERIOD);
    let mut before = (Instant::now(), counters.totals());
    loop {
        tick.tick().await;
        let now = (Instant::now(), counters.totals());
        let r = Rates::between(
            before.1,
            now.1,
            now.0.duration_since(before.0).as_secs_f64(),
        );
        *rates.lock().unwrap_or_else(|e| e.into_inner()) = r;
        before = now;
    }
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod tests;
