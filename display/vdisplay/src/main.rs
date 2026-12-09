//! `vdisplay`: the program display service (vstack#51).

use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use vdisplay::api::{self, AppState};
use vdisplay::audio::{self, Queue};
use vdisplay::config::Config;
use vdisplay::counters::{Counters, Rates};
use vdisplay::pipeline::{self, Shared};
use vdisplay::present::Mailbox;

#[derive(Parser, Debug)]
#[command(
    version,
    about = "The vstack program display: NDI picture to HDMI, its sound to ALSA"
)]
struct Args {
    /// The config file (JSON). Missing = the defaults, saved there on the first PUT.
    #[arg(long, default_value = "/etc/vstack/vdisplay.json")]
    config: PathBuf,
    /// Where the HTTP API listens.
    #[arg(long, default_value = "0.0.0.0:8790")]
    listen: String,
}

/// One NDI finder for the process's life (av-ndi's NdiFinder), made on the first listing.
static FINDER: std::sync::Mutex<Option<av_ndi::ndi::NdiFinder>> = std::sync::Mutex::new(None);

/// What the box can show and play from: the NDI sources it sees, its ALSA devices, its DRM cards.
fn list_sources() -> vdisplay::config::Sources {
    vdisplay::api::sources_from(
        list_ndi(),
        vdisplay::audio::list_pcms(),
        vdisplay::kms::list_cards(),
    )
}

/// The NDI sources the process's finder sees. The lock is held over a new finder's first wait
/// (1.5 s): a listing that comes meanwhile waits for it, once in the process's life.
fn list_ndi() -> Result<Vec<vdisplay::config::NdiSource>, String> {
    let mut finder = FINDER.lock().unwrap_or_else(|e| e.into_inner());
    let wait = vdisplay::api::ndi_wait_ms(finder.is_none());
    if finder.is_none() {
        *finder = Some(av_ndi::ndi::NdiFinder::new().map_err(|e| format!("ndi: {e:#}"))?);
    }
    let f = finder.as_mut().expect("set above");
    Ok(f.sources(wait)
        .into_iter()
        .map(|s| vdisplay::config::NdiSource {
            name: s.name,
            address: s.address,
        })
        .collect())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    // A refused file does not stop the service: it runs on the defaults, the status names the
    // error and a valid PUT replaces it (a crash loop would leave nothing to PUT to).
    let (config, config_error) = match vdisplay::config::load(&args.config) {
        Ok(c) => (c, None),
        Err(e) => {
            tracing::error!("{e}; running on the defaults until a valid config is PUT");
            (Config::default(), Some(e))
        }
    };
    tracing::info!(
        "vdisplay {} starting: config {}, API on {}",
        env!("CARGO_PKG_VERSION"),
        args.config.display(),
        args.listen
    );
    let (tx, rx) = watch::channel(config);
    let started_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let state = AppState {
        run_id: vdisplay::api::run_id(started_ms, std::process::id()),
        config: tx,
        config_path: args.config,
        counters: Arc::new(Counters::default()),
        rates: Arc::new(Mutex::new(Rates::default())),
        window: Arc::default(),
        put_lock: Arc::default(),
        config_error: Arc::new(Mutex::new(config_error)),
        running: Arc::new(AtomicBool::new(true)),
        sources: Arc::new(list_sources),
        listing: Arc::new(tokio::sync::Semaphore::new(1)),
        listing_wait: vdisplay::api::LISTING_WAIT,
        listing_since: Arc::default(),
    };
    let running = state.running.clone();
    let shared = Arc::new(Shared::default());
    // the newest arrived picture, drawn on arrival by the video side (vstack#51)
    let arrivals = Arc::new(Mailbox::default());
    let queue = Arc::new(Queue::default());
    // A pipeline thread that panics ends the process, so systemd restarts the unit (Restart=
    // always) instead of a live service showing and playing nothing.
    let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
        let label = name.to_string();
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
                    tracing::error!("vdisplay: the {label} thread panicked; exiting for a restart");
                    std::process::exit(70);
                }
            })
            .with_context(|| format!("starting the {name} thread"))
    };
    let threads = [
        spawn("vdisplay-input", {
            let (rx, sh, a, q, c, r) = (
                rx.clone(),
                shared.clone(),
                arrivals.clone(),
                queue.clone(),
                state.counters.clone(),
                running.clone(),
            );
            Box::new(move || pipeline::run_input(rx, sh, a, q, c, r))
        })?,
        spawn("vdisplay-video", {
            let (rx, sh, a, c, r) = (
                rx.clone(),
                shared.clone(),
                arrivals.clone(),
                state.counters.clone(),
                running.clone(),
            );
            Box::new(move || pipeline::run_video(rx, sh, a, c, r))
        })?,
        spawn("vdisplay-audio", {
            let (rx, q, c, r) = (
                rx.clone(),
                queue.clone(),
                state.counters.clone(),
                running.clone(),
            );
            Box::new(move || audio::run_output(rx, q, c, r))
        })?,
    ];
    tokio::spawn(api::run_rates(
        state.counters.clone(),
        state.rates.clone(),
        state.window.clone(),
    ));
    // systemd stops a unit with SIGTERM; a terminal with SIGINT.
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing the SIGTERM handler")?;
    let listener = tokio::net::TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    // the peer address names who changed the config (airuleset#1448)
    axum::serve(
        listener,
        api::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown({
        let running = running.clone();
        async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            tracing::info!("vdisplay: shutdown signal received");
            // Stop the picture and sound now: the HTTP drain may wait on a live /api/ws.
            running.store(false, Ordering::Relaxed);
        }
    })
    .await?;
    running.store(false, Ordering::Relaxed);
    // The input thread may sit in the NDI finder for its whole window: the threads are not joined
    // past a short grace, the process exits and systemd sees a clean stop.
    let grace = std::time::Instant::now() + std::time::Duration::from_secs(2);
    for t in threads {
        while !t.is_finished() && std::time::Instant::now() < grace {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if t.is_finished() {
            let name = t.thread().name().unwrap_or("?").to_string();
            if t.join().is_err() {
                tracing::error!("vdisplay: the {name} thread panicked");
            }
        }
    }
    Ok(())
}
