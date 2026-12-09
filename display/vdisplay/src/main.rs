//! `vdisplay`: the program display service (vstack#51).

use anyhow::{Context, Result};
use clap::Parser;
use std::future::IntoFuture;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use tracing::Instrument;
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
    /// [default: /etc/vstack/vdisplay.json]
    #[arg(long)]
    config: Option<PathBuf>,
    /// Where the HTTP API listens. [default: 0.0.0.0:8790]
    #[arg(long)]
    listen: Option<String>,
    /// One screen per HDMI output (vstack#67), as `<config file>=<listen address>`, once per
    /// screen: each is a whole vdisplay with its own config, API, picture and sound. Replaces
    /// --config/--listen.
    #[arg(long = "screen")]
    screen: Vec<String>,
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
    let screens = vdisplay::config::screens(args.config, args.listen, &args.screen)
        .map_err(anyhow::Error::msg)?;
    let started_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let run_id = vdisplay::api::run_id(started_ms, std::process::id());
    tracing::info!(
        "vdisplay {} starting: {} screen(s)",
        env!("CARGO_PKG_VERSION"),
        screens.len()
    );
    // One for the process: shutdown stops every screen, and one source listing runs at a time
    // (one NDI finder).
    let running = Arc::new(AtomicBool::new(true));
    let listing = Arc::new(tokio::sync::Semaphore::new(1));
    let listing_since: Arc<Mutex<Option<tokio::time::Instant>>> = Arc::default();
    let (stop_tx, stop_rx) = watch::channel(false);
    let many = screens.len() > 1;
    let mut threads = Vec::new();
    let mut servers = tokio::task::JoinSet::new();
    for (i, screen) in screens.into_iter().enumerate() {
        // Each screen's log lines carry its number when there are several.
        let span = if many {
            tracing::info_span!("screen", n = i + 1)
        } else {
            tracing::Span::none()
        };
        // Entered for the sync steps only: never held across an await.
        let entered = span.enter();
        // A refused file does not stop the service: it runs on the defaults, the status names
        // the error and a valid PUT replaces it (a crash loop would leave nothing to PUT to).
        let (config, config_error) = match vdisplay::config::load(&screen.config) {
            Ok(c) => (c, None),
            Err(e) => {
                tracing::error!("{e}; running on the defaults until a valid config is PUT");
                (Config::default(), Some(e))
            }
        };
        tracing::info!(
            "config {}, API on {}",
            screen.config.display(),
            screen.listen
        );
        let (tx, rx) = watch::channel(config);
        let state = AppState {
            run_id: run_id.clone(),
            config: tx,
            config_path: screen.config,
            counters: Arc::new(Counters::default()),
            rates: Arc::new(Mutex::new(Rates::default())),
            window: Arc::default(),
            put_lock: Arc::default(),
            config_error: Arc::new(Mutex::new(config_error)),
            running: running.clone(),
            sources: Arc::new(list_sources),
            listing: listing.clone(),
            listing_wait: vdisplay::api::LISTING_WAIT,
            listing_since: listing_since.clone(),
        };
        let suffix = if many {
            format!("{}", i + 1)
        } else {
            String::new()
        };
        threads.extend(start_pipeline(
            &suffix,
            &span,
            rx,
            &state.counters,
            &running,
        )?);
        drop(entered);
        tokio::spawn(
            api::run_rates(
                state.counters.clone(),
                state.rates.clone(),
                state.window.clone(),
            )
            .instrument(span.clone()),
        );
        let listener = tokio::net::TcpListener::bind(&screen.listen)
            .await
            .with_context(|| format!("binding {}", screen.listen))?;
        let mut stop = stop_rx.clone();
        // the peer address names who changed the config (airuleset#1448)
        let serve = axum::serve(
            listener,
            api::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = stop.wait_for(|s| *s).await;
        });
        servers.spawn(serve.into_future().instrument(span.clone()));
    }
    // systemd stops a unit with SIGTERM; a terminal with SIGINT.
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing the SIGTERM handler")?;
    let mut failed: Option<anyhow::Error> = None;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => tracing::info!("vdisplay: shutdown signal received"),
        _ = term.recv() => tracing::info!("vdisplay: shutdown signal received"),
        // a screen's server ending on its own is a failure: stop the whole process
        Some(r) = servers.join_next() => {
            failed = Some(match r {
                Ok(Ok(())) => anyhow::anyhow!("an API server stopped"),
                Ok(Err(e)) => anyhow::Error::from(e).context("an API server failed"),
                Err(e) => anyhow::Error::from(e).context("an API server task"),
            });
        }
    }
    // Stop the picture and sound now: the HTTP drain may wait on a live /api/ws.
    running.store(false, Ordering::Relaxed);
    let _ = stop_tx.send(true);
    while servers.join_next().await.is_some() {}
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
    if let Some(e) = failed {
        return Err(e);
    }
    Ok(())
}

/// One screen's pipeline threads: the NDI input, the picture, the sound (`suffix` = the screen's
/// number in their names when there are several). A pipeline thread that panics ends the
/// process, so systemd restarts the unit (Restart=always) instead of a live service showing and
/// playing nothing.
fn start_pipeline(
    suffix: &str,
    span: &tracing::Span,
    rx: watch::Receiver<Config>,
    counters: &Arc<Counters>,
    running: &Arc<AtomicBool>,
) -> Result<Vec<std::thread::JoinHandle<()>>> {
    let shared = Arc::new(Shared::default());
    // the newest arrived picture, drawn on arrival by the video side (vstack#51)
    let arrivals = Arc::new(Mailbox::default());
    let queue = Arc::new(Queue::default());
    let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
        let name = format!("{name}{suffix}");
        let label = name.clone();
        let span = span.clone();
        std::thread::Builder::new()
            .name(name.clone())
            .spawn(move || {
                let _entered = span.enter();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
                    tracing::error!("vdisplay: the {label} thread panicked; exiting for a restart");
                    std::process::exit(70);
                }
            })
            .with_context(|| format!("starting the {name} thread"))
    };
    Ok(vec![
        spawn("vdisplay-input", {
            let (rx, sh, a, q, c, r) = (
                rx.clone(),
                shared.clone(),
                arrivals.clone(),
                queue.clone(),
                counters.clone(),
                running.clone(),
            );
            Box::new(move || pipeline::run_input(rx, sh, a, q, c, r))
        })?,
        spawn("vdisplay-video", {
            let (rx, sh, a, c, r) = (
                rx.clone(),
                shared.clone(),
                arrivals.clone(),
                counters.clone(),
                running.clone(),
            );
            Box::new(move || pipeline::run_video(rx, sh, a, c, r))
        })?,
        spawn("vdisplay-audio", {
            let (q, c, r) = (queue.clone(), counters.clone(), running.clone());
            Box::new(move || audio::run_output(rx, q, c, r))
        })?,
    ])
}
