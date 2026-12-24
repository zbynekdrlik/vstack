//! The HTTP API (vstack#51, the house service stack) dcontroller drives (dcontroller#197):
//! `GET /api/status`, `GET`/`PUT /api/config` (validated, saved, applied live through a watch
//! channel, revisioned by ETag / If-Match), `GET /api/sources` (what the box can show and play
//! from, for dcontroller's pickers), `GET /api/schema` (the config's JSON Schema) and `/api/ws`,
//! the status once a second. The status carries the service's own `health` and `problems`
//! (airuleset#1448's rig service contract).

use crate::config::{Config, Health, Sources, Status, VideoLibrary};
use crate::counters::{Counters, Rates};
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
    /// This process's run ([`run_id`]): the status names it, so a restart reads as a new run.
    pub run_id: String,
    pub config: watch::Sender<Config>,
    pub config_path: PathBuf,
    /// The running screens and receivers (vstack#67): each screen's counters, rates and window.
    pub screens: crate::screens::Screens,
    /// One PUT at a time: the saved file and the live config are always the same one.
    pub put_lock: Arc<tokio::sync::Mutex<()>>,
    /// What was wrong with the config file at start: it was refused (the service then runs on the
    /// defaults), or used without what this version does not know. `None` once a config is PUT.
    pub config_error: Arc<Mutex<Option<String>>>,
    /// Cleared at shutdown: an open /api/ws ends, so the HTTP drain never waits on it.
    pub running: Arc<std::sync::atomic::AtomicBool>,
    /// What the box can show and play from (`GET /api/sources`), run on a blocking-pool thread
    /// (the NDI wait, the device scans).
    /// The NDI sources come from the library it is given.
    pub sources: Arc<dyn Fn(VideoLibrary) -> Sources + Send + Sync>,
    /// The box's HDMI connectors by name (the schema's screens).
    pub connectors: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    /// One listing at a time: a burst of requests waits here, not on blocking-pool threads
    /// (which the config save also uses).
    pub listing: Arc<tokio::sync::Semaphore>,
    /// How long a listing waits for its turn before answering 503 (a wedged scan, e.g. a hung
    /// device call, never piles requests up without limit).
    pub listing_wait: Duration,
    /// When the running listing took its turn (`None` = none runs): its time queued for a
    /// blocking thread included.
    pub listing_since: Arc<Mutex<Option<Instant>>>,
    /// The process's CPU set, kept on the config's `cpus` (vstack#51): the status reads it.
    pub cpus: Arc<crate::cpus::Affinity>,
    /// The page's usage log (vstack#66): `POST /api/ui-usage`, `GET /api/ui-usage/summary`.
    pub usage: Arc<crate::usage::UsageStore>,
    /// mediabox's machine identity file (vstack#75, [`crate::config::rig::MACHINE_FILE`]), read
    /// on each status: mediabox may write it after the service started.
    pub machine_path: PathBuf,
    /// Where the service's own on/off is kept (vstack#75): off survives a restart.
    pub state_path: PathBuf,
    /// Why the saved on/off could not be read at start or written by the last `PUT /api/state`.
    pub state_error: Arc<Mutex<Option<String>>>,
    /// Told each on/off applied (the process lets its NDI finder go while off). Called inline
    /// on the async worker under `put_lock`, in order: it must never block.
    pub on_power: Arc<dyn Fn(crate::config::rig::PowerState) + Send + Sync>,
}

/// The machine from the identity file at `path` (vstack#75): `None` without one, the error when
/// it exists but is refused.
pub fn read_machine(
    path: &std::path::Path,
) -> (Option<crate::config::rig::Machine>, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => match crate::config::rig::machine_from_json(&text) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
        Err(e) => (None, Some(format!("{}: {e}", path.display()))),
    }
}

/// The saved on/off at `path` (vstack#75): on when there is none; on, with the error, when it
/// cannot be read (the API stays up to set it again).
pub fn read_state(path: &std::path::Path) -> (crate::config::rig::PowerState, Option<String>) {
    use crate::config::rig::{state_from_json, PowerState};
    match std::fs::read_to_string(path) {
        Ok(text) => match state_from_json(&text) {
            Ok(p) => (p, None),
            Err(e) => (
                PowerState::On,
                Some(format!("{} refused, running on: {e}", path.display())),
            ),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (PowerState::On, None),
        Err(e) => (
            PowerState::On,
            Some(format!("{} not read, running on: {e}", path.display())),
        ),
    }
}

/// A run's id: when it started (ms since the epoch) and its pid, both hex.
pub fn run_id(started_ms: u128, pid: u32) -> String {
    format!("{started_ms:x}-{pid:x}")
}

/// What a listing waits for its turn in the service.
pub const LISTING_WAIT: Duration = Duration::from_secs(crate::config::LISTING_WAIT_S);

/// How long a listing waits for the NDI finder to hear the LAN: a new finder needs a moment
/// (ms), a kept one is up to date.
pub fn ndi_wait_ms(new_finder: bool) -> u32 {
    if new_finder {
        1500
    } else {
        0
    }
}

/// A delay counter as the status shows it: `None` while nothing is measured (0).
pub fn measured_ms(us: &std::sync::atomic::AtomicI64) -> Option<f64> {
    match us.load(Ordering::Relaxed) {
        0 => None,
        v => Some(v as f64 / 1000.0),
    }
}

impl AppState {
    pub fn status(&self) -> Status {
        let config = self.config.borrow().clone();
        let power = self.screens.power();
        let on = power == crate::config::rig::PowerState::On;
        let running = self.screens.running();
        let mut screens = std::collections::BTreeMap::new();
        for (key, sc) in &config.screens {
            // a disabled screen is stopped at once ([`crate::screens::Screens::apply`]): nothing runs for it
            let mut st = running
                .iter()
                .find(|r| &r.key == key)
                .map(|r| r.status())
                .unwrap_or_default();
            // off (vstack#75): every screen is dark, and a dark screen that is fine is ok
            st.enabled = sc.enabled && on;
            let runs = crate::config::ScreenConfig {
                enabled: st.enabled,
                ..sc.clone()
            };
            (st.health, st.problems) = crate::config::judge_screen(&st, &runs);
            screens.insert(key.clone(), st);
        }
        // the process's own figures: every screen's rates carry the same (getrusage)
        let (cpu_pct, minor_faults_ps) = screens
            .values()
            .find(|s| s.enabled)
            .map(|s| (s.rates.cpu_pct, s.rates.minor_faults_ps))
            .unwrap_or_default();
        let console_error = running.iter().find_map(|r| {
            r.counters()
                .console_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        });
        let (cpus, cpus_error) = self.cpus.status();
        let (machine, machine_error) = read_machine(&self.machine_path);
        let mut s = Status {
            app: "vdisplay".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            run_id: self.run_id.clone(),
            health: Health::Ok,
            problems: vec![],
            config,
            config_error: self
                .config_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            console_error,
            cpu_pct,
            minor_faults_ps,
            cpus,
            cpus_error,
            listing_busy_s: self
                .listing_since
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .map(|t| t.elapsed().as_secs_f64()),
            contract: crate::config::rig::CONTRACT,
            machine,
            machine_error,
            state: power,
            switchable: true,
            state_error: self
                .state_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            screens,
            receivers: self.screens.receivers(),
        };
        (s.health, s.problems) = crate::config::judge(&s);
        s
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/status", get(get_status))
        .route("/api/state", axum::routing::put(put_state))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/ws", get(ws))
        .route("/api/sources", get(get_sources))
        .route("/api/schema", get(get_schema))
        .route(
            vdisplay_config::usage::INGEST_PATH,
            axum::routing::post(crate::usage::ingest).layer(axum::extract::DefaultBodyLimit::max(
                vdisplay_config::usage::MAX_BODY_BYTES,
            )),
        )
        .route(
            vdisplay_config::usage::SUMMARY_PATH,
            get(crate::usage::summary),
        )
        .fallback(page)
        .with_state(state)
}

/// The page and its files (vdisplay-ui's Trunk build, embedded with the `ui` feature).
#[cfg(feature = "ui")]
#[derive(rust_embed::Embed)]
#[folder = "../vdisplay-ui/dist"]
// A build without Trunk's output (CI's --all-features lint and tests) embeds nothing. The release
// job and the page-e2e job run Trunk first, so theirs carries the page.
#[allow_missing = true]
struct Page;

/// A file of the embedded page: its media type and bytes (`None` in a build without the page,
/// or without Trunk's output).
fn page_file(path: &str) -> Option<(String, Vec<u8>)> {
    #[cfg(feature = "ui")]
    {
        Page::get(path).map(|f| (f.metadata.mimetype().to_string(), f.data.into_owned()))
    }
    #[cfg(not(feature = "ui"))]
    {
        let _ = path;
        None
    }
}

/// The web page at `/`, its files by name; a build without the page answers `/` with a line
/// naming the API, any other path with 404.
async fn page(method: axum::http::Method, uri: axum::http::Uri) -> Response {
    // GET (and HEAD, its header-only twin) reads the page; any other method on an unknown path
    // is 404 (not 405).
    if !matches!(method, axum::http::Method::GET | axum::http::Method::HEAD) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    if let Some((mime, data)) = page_file(path) {
        return ([(axum::http::header::CONTENT_TYPE, mime)], data).into_response();
    }
    if path == "index.html" {
        return NO_PAGE.into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

/// Merge the three listings into what `GET /api/sources` answers: a listing that failed leaves
/// its list empty and says why in `errors`.
pub fn sources_from(
    ndi: Result<Vec<crate::config::NdiSource>, String>,
    pcms: (Vec<String>, Vec<String>),
    cards: (Vec<crate::config::CardInfo>, Vec<String>),
) -> Sources {
    let mut out = Sources {
        cards: cards.0,
        errors: cards.1,
        ..Sources::default()
    };
    match ndi {
        Ok(n) => out.ndi = n,
        Err(e) => out.errors.push(e),
    }
    out.pcms = pcms.0;
    out.errors.extend(pcms.1);
    out
}

/// What `/` says in a build without the page.
pub const NO_PAGE: &str =
    "vdisplay: the API is /api/status, /api/state, /api/config, /api/sources, /api/schema, /api/ws and /api/ui-usage/summary; the page is not in this build";

async fn get_status(State(s): State<AppState>) -> Json<Status> {
    Json(s.status())
}

/// Marks a listing's scan as running for the status, until it ends, a panic included.
struct Busy(Arc<Mutex<Option<Instant>>>);

impl Busy {
    fn start(since: Arc<Mutex<Option<Instant>>>) -> Self {
        *since.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        Self(since)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

async fn get_sources(State(s): State<AppState>) -> Response {
    let wait = tokio::time::timeout(s.listing_wait, s.listing.clone().acquire_owned()).await;
    let permit = match wait {
        Ok(Ok(p)) => p,
        Ok(Err(_)) => return error(StatusCode::SERVICE_UNAVAILABLE, "shutting down".into()),
        Err(_) => {
            tracing::warn!(
                "api: a listing waited {:?} for its turn; the running scan may be wedged",
                s.listing_wait
            );
            let mut res = error(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "an earlier listing is still running after {:?}",
                    s.listing_wait
                ),
            );
            // Retry-After is the turn wait, not an estimate of when a wedged scan ends: a retry
            // may meet another 503 (status.listing_busy_s shows how long the scan has run).
            res.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from(s.listing_wait.as_secs().max(1)),
            );
            return res;
        }
    };
    let list = s.sources.clone();
    let library = s.config.borrow().listing_library();
    // Busy from the moment the turn is taken (a scan queued for a blocking thread shows too).
    let busy = Busy::start(s.listing_since.clone());
    // The permit goes with the scan: a request dropped mid-scan still holds it until the scan ends.
    match tokio::task::spawn_blocking(move || {
        let _one_at_a_time = permit;
        let _busy = busy;
        list(library)
    })
    .await
    {
        Ok(sources) => Json(sources).into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("listing the sources: {e}"),
        ),
    }
}

async fn get_config(State(s): State<AppState>) -> Response {
    let cfg = s.config.borrow().clone();
    let etag = cfg.etag();
    ([(axum::http::header::ETAG, etag)], Json(cfg)).into_response()
}

#[derive(Serialize)]
struct ApiError {
    error: String,
}

pub(crate) fn error(code: StatusCode, msg: String) -> Response {
    tracing::warn!("api: {msg}");
    (code, Json(ApiError { error: msg })).into_response()
}

/// Replace the whole config: validate, save (temp file + rename, so a crash never leaves half a
/// file), then apply. A refused config changes nothing.
async fn put_config(
    State(s): State<AppState>,
    ext: axum::http::Extensions,
    headers: axum::http::HeaderMap,
    body: String,
) -> Response {
    let cfg = match Config::from_json(&body) {
        Ok(c) => c,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let _one_at_a_time = s.put_lock.lock().await;
    // dcontroller#197: a write names the revision it was made from; another editor's write in
    // between makes it stale (412), never a silent overwrite. Without If-Match it is taken as is.
    // RFC 9110 5.3: repeated If-Match lines are one comma list
    let lines: Vec<String> = headers
        .get_all(axum::http::header::IF_MATCH)
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_bytes()).to_string())
        .collect();
    if !lines.is_empty() {
        let want = lines.join(", ");
        let current = s.config.borrow().clone();
        if !current.if_match_allows(&want) {
            // RFC 9110 13.1.1: a failed If-Match is 412 Precondition Failed
            return error(
                StatusCode::PRECONDITION_FAILED,
                format!(
                    "config changed since it was read (If-Match {want}, now {})",
                    current.etag()
                ),
            );
        }
    }
    if let Err(e) = save(&s.config_path, &cfg).await {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("config not saved to {}: {e}", s.config_path.display()),
        );
    }
    // airuleset#1448: every change is logged with who made it, before and after
    let before = s.config.send_replace(cfg.clone());
    tracing::info!(
        "{}",
        change_line(&who(&ext, &headers), &before, &cfg, &s.config_path)
    );
    *s.config_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let etag = cfg.etag();
    ([(axum::http::header::ETAG, etag)], Json(cfg)).into_response()
}

/// Who sent a request: the peer address (when the server keeps it) and the client's name.
fn who(ext: &axum::http::Extensions, headers: &axum::http::HeaderMap) -> String {
    let addr = ext
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown peer".to_string());
    // the client names itself: quoted and escaped (it can never pass for another field of the
    // line), and cut to a sane length
    match headers.get(axum::http::header::USER_AGENT).map(|v| {
        String::from_utf8_lossy(v.as_bytes())
            .chars()
            .take(USER_AGENT_MAX)
            .collect::<String>()
    }) {
        Some(agent) => format!("{addr} {agent:?}"),
        None => addr,
    }
}

/// `PUT /api/state` (vstack#75, rig-service contract §3): `{"state": "on"|"off"}` turns the
/// service's function on or off. Saved first (off survives a restart), then applied, logged
/// with its caller; 202 + the status read back (accepted: the stopped screens' threads let their
/// devices go within a moment). 400 for another body, 409 while another change (this or a
/// config PUT) runs: nothing queues. A state that cannot be saved is a server fault, 500, and is
/// not applied.
async fn put_state(
    State(s): State<AppState>,
    ext: axum::http::Extensions,
    headers: axum::http::HeaderMap,
    body: String,
) -> Response {
    use crate::config::rig::{state_from_json, state_json};
    let want = match state_from_json(&body) {
        Ok(p) => p,
        Err(e) => return error(StatusCode::BAD_REQUEST, e),
    };
    let Ok(_one_at_a_time) = s.put_lock.try_lock() else {
        return error(
            StatusCode::CONFLICT,
            "another change is running; try again".into(),
        );
    };
    if let Err(e) = write_atomic(&s.state_path, state_json(want).as_bytes()).await {
        let msg = format!("state not saved to {}: {e}", s.state_path.display());
        *s.state_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg.clone());
        return error(StatusCode::INTERNAL_SERVER_ERROR, msg);
    }
    *s.state_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let before = s.screens.power();
    s.screens.set_power(want);
    // the config the API holds now, also one a PUT saved that `follow` has not applied yet: on
    // brings back that one, never an older one (vstack#75 review)
    s.screens.apply_latest(|| s.config.borrow().clone());
    // never waits (a listing in progress lets the finder go itself), so it runs here, in the
    // order the changes come under `put_lock`
    (s.on_power)(want);
    tracing::info!(
        "{}",
        state_line(&who(&ext, &headers), before, want, &s.state_path)
    );
    (StatusCode::ACCEPTED, Json(s.status())).into_response()
}

/// The log line of an applied on/off: who, before and after.
pub fn state_line(
    who: &str,
    before: crate::config::rig::PowerState,
    after: crate::config::rig::PowerState,
    path: &std::path::Path,
) -> String {
    if before == after {
        return format!(
            "api: state from {who} saved to {}, unchanged: {}",
            path.display(),
            after.name()
        );
    }
    format!(
        "api: state changed by {who}, saved to {}: {} -> {}",
        path.display(),
        before.name(),
        after.name()
    )
}

/// The most of a client's User-Agent a change line keeps (chars).
pub const USER_AGENT_MAX: usize = 128;

/// The log line of an applied config: who, before and after (the whole JSON, one line each).
pub fn change_line(who: &str, before: &Config, after: &Config, path: &std::path::Path) -> String {
    let one = |c: &Config| serde_json::to_string(c).unwrap_or_default();
    if before == after {
        return format!(
            "api: config from {who} saved to {}, unchanged: {}",
            path.display(),
            one(after)
        );
    }
    format!(
        "api: config changed by {who}, saved to {}: before {} after {}",
        path.display(),
        one(before),
        one(after)
    )
}

/// `GET /api/schema`: the config's JSON Schema, dcontroller's form.
/// The box's connectors are listed as screens (vstack#67), read without a forced probe.
async fn get_schema(State(s): State<AppState>) -> Json<serde_json::Value> {
    let connectors = s.connectors.clone();
    let names = tokio::task::spawn_blocking(move || connectors())
        .await
        .unwrap_or_default();
    Json(crate::config::config_schema(&names))
}

/// Write a config file atomically: a temp file, flushed to disk, renamed over the old one.
pub async fn save(path: &std::path::Path, cfg: &Config) -> std::io::Result<()> {
    write_atomic(path, cfg.to_json().as_bytes()).await
}

/// Write `bytes` to `path` atomically: a temp file (`<path>.tmp`), flushed to disk, renamed over
/// the old one; a failed write leaves no temp file. The config and the usage log (vstack#66).
pub async fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let written = async {
        let mut f = tokio::fs::File::create(&tmp).await?;
        f.write_all(bytes).await?;
        f.sync_all().await?;
        drop(f);
        tokio::fs::rename(&tmp, path).await
    }
    .await;
    if let Err(e) = written {
        // Leave no half-written temp file behind (the next write would overwrite it anyway).
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    // The rename is durable only once its directory is. Best effort: the file is already
    // replaced, so a failed directory sync must not report the save as failed.
    let dir = config_dir(path);
    let synced = async { tokio::fs::File::open(dir).await?.sync_all().await }.await;
    if let Err(e) = synced {
        tracing::warn!(
            "api: {} saved, its directory {} not synced: {e}",
            path.display(),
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

/// Take a screen's rates once a period, for the status, until `running` clears.
pub async fn run_rates(
    counters: Arc<Counters>,
    rates: Arc<Mutex<Rates>>,
    window: Arc<Mutex<Option<crate::config::HealthWindow>>>,
    running: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut tick = tokio::time::interval(STATUS_PERIOD);
    // an interval's first tick is at once: take the start reading on it, so the first rates
    // cover a whole period (never a microsecond window that turns one frame into thousands/s)
    tick.tick().await;
    let start = Instant::now();
    let mut before = (start, counters.totals());
    // draws before the start reading belong to no period
    counters.take_draws();
    let mut ring = crate::config::WindowRing::default();
    let mut told = crate::counters::Told::default();
    let av = || counters.av_offset_us.load(Ordering::Relaxed);
    ring.push(0.0, before.1, av(), counters.source().as_deref());
    while running.load(Ordering::Relaxed) {
        tick.tick().await;
        let now = (Instant::now(), counters.totals());
        // (a connect between the totals and this read tags one reading with the new source:
        // the window then starts a tick early, its rates still the new source's own)
        let source = counters.source();
        let w = ring.push(
            now.0.duration_since(start).as_secs_f64(),
            now.1,
            av(),
            source.as_deref(),
        );
        let mut r = Rates::between(
            before.1,
            now.1,
            now.0.duration_since(before.0).as_secs_f64(),
        );
        // the draws of this period (vstack#51: what the A/V cost reads beside the faults)
        (r.draw_median_us, r.draw_p99_us) = counters.take_draws().unzip();
        // both under the rates lock (taken first, as status() does): a status never pairs one
        // reading's rates with the next one's window
        let mut rates = rates.lock().unwrap_or_else(|e| e.into_inner());
        *rates = r;
        *window.lock().unwrap_or_else(|e| e.into_inner()) = w;
        before = now;
        if let Some(line) = counters.lost_line(&mut told, now.0.into()) {
            tracing::info!("{line}");
        }
    }
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod tests;
