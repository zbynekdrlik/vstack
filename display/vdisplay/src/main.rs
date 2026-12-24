//! `vdisplay`: the program display service (vstack#51).

use anyhow::{Context, Result};
use av_ndi::library_choice::NdiLibraryChoice;
use av_ndi::start_mark;
use clap::Parser;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use vdisplay::api::{self, AppState};
use vdisplay::config::Config;
use vdisplay::libraries::Libraries;
use vdisplay::screens::{Screens, Threads};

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
    /// The page's usage log (vstack#66). Missing = an empty log, created on the first batch.
    #[arg(long, default_value = vdisplay::usage::DEFAULT_PATH)]
    usage: PathBuf,
    /// The service's own on/off (vstack#75). Missing = on.
    #[arg(long, default_value = "/var/lib/vdisplay/state.json")]
    state: PathBuf,
    /// mediabox's machine identity (vstack#75). Missing = no `machine` in the status.
    #[arg(long, default_value = vdisplay::config::rig::MACHINE_FILE)]
    machine: PathBuf,
}

/// One NDI finder for the process's life (av-ndi's NdiFinder), made on the first listing; let go
/// and never made while the service is off (vstack#75).
static FINDER: vdisplay::finder::Kept<av_ndi::ndi::NdiFinder> = vdisplay::finder::Kept::new();

/// What the box can show and play from: the NDI sources `library` sees, its ALSA devices, its DRM
/// cards.
fn list_sources(library: &NdiLibraryChoice) -> vdisplay::config::Sources {
    vdisplay::api::sources_from(
        list_ndi(library),
        vdisplay::audio::list_pcms(),
        vdisplay::kms::list_cards(),
    )
}

/// The NDI sources the process's finder sees. The lock is held over a new finder's first wait
/// (1.5 s): a listing that comes meanwhile waits for it, once each time the service is switched on or the
/// library changes.
fn list_ndi(choice: &NdiLibraryChoice) -> Result<Vec<vdisplay::config::NdiSource>, String> {
    let of = std::cell::Cell::default();
    FINDER.with(
        || {
            let library = vdisplay::libraries::for_search(choice);
            of.set(vdisplay::pipeline::ndi_library(library));
            library
        },
        || {
            av_ndi::ndi::NdiFinder::with_library(of.get()).map_err(|e| {
                choice.failed(of.get(), &e);
                format!("ndi: {e:#}")
            })
        },
        |f, new| {
            let _mark = new.then(|| choice.first_search(of.get()));
            f.sources(vdisplay::api::ndi_wait_ms(new))
                .into_iter()
                .map(|s| vdisplay::config::NdiSource {
                    name: s.name,
                    address: s.address,
                })
                .collect()
        },
    )
}

/// The box's connector names, every card's, in card order (the schema's screens, vstack#67).
fn list_connectors() -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for card in vdisplay::kms::list_cards().0 {
        for c in card.connectors {
            if !names.contains(&c.name) {
                names.push(c.name);
            }
        }
    }
    names
}

#[tokio::main]
async fn main() -> Result<()> {
    let ended = run().await;
    // whatever ended it: it is not the fault of a library that starts now
    start_mark::take_back();
    ended
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    // The status tells what is wrong with the file until a config is PUT. A refused file does not stop
    // the service (a crash loop would leave nothing to PUT to).
    let (config, config_error) = match vdisplay::config::load(&args.config) {
        Ok((c, wrong)) => {
            if let Some(w) = &wrong {
                tracing::warn!("{w}");
            }
            (c, wrong)
        }
        Err(e) => {
            let e = format!("{e}; running on the defaults until a config is saved");
            tracing::error!("{e}");
            (Config::default(), Some(e))
        }
    };
    tracing::info!(
        "vdisplay {} starting: config {}, API on {}, screens {}",
        env!("CARGO_PKG_VERSION"),
        args.config.display(),
        args.listen,
        config
            .screens
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    let (tx, rx) = watch::channel(config.clone());
    // the CPU set first (vstack#51): every thread made after this inherits it, and it is kept
    // on each applied config and re-applied every few seconds (the NDI SDK's own threads)
    let cpus = Arc::new(vdisplay::cpus::Affinity::new(Arc::new(
        vdisplay::cpus::Proc,
    )));
    cpus.apply(config.cpus.as_deref());
    tokio::spawn(cpus.clone().follow(tx.subscribe()));
    let started_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    // every screen of the config, each on its own HDMI output; one receiver per source
    // (vstack#67), brought to each config the API applies
    let libraries = Libraries::new(args.state.with_file_name("ndi-library-starts"));
    let screens = Screens::new(Arc::new(Threads), libraries.clone());
    // off survives a restart (vstack#75): the saved on/off before any screen starts
    let (power, state_error) = vdisplay::api::read_state(&args.state);
    if let Some(e) = &state_error {
        tracing::error!("{e}");
    }
    tracing::info!(
        "vdisplay: state {} ({})",
        power.name(),
        args.state.display()
    );
    FINDER.set_power(power);
    // systemd stops a unit with SIGTERM; a terminal with SIGINT. Before the first library starts:
    // `start_mark` has a handler of its own for a program without one.
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("installing the SIGTERM handler")?;
    screens.set_power(power);
    screens.apply(&config);
    tokio::spawn(screens.clone().follow(rx));
    let state = AppState {
        run_id: vdisplay::api::run_id(started_ms, std::process::id()),
        config: tx,
        config_path: args.config,
        screens: screens.clone(),
        put_lock: Arc::default(),
        config_error: Arc::new(Mutex::new(config_error)),
        running: Arc::new(AtomicBool::new(true)),
        sources: Arc::new(move |library| list_sources(libraries.list(library))),
        connectors: Arc::new(list_connectors),
        listing: Arc::new(tokio::sync::Semaphore::new(1)),
        listing_wait: vdisplay::api::LISTING_WAIT,
        listing_since: Arc::default(),
        cpus,
        usage: Arc::new(vdisplay::usage::UsageStore::open(args.usage)),
        machine_path: args.machine,
        state_path: args.state,
        state_error: Arc::new(Mutex::new(state_error)),
        on_power: Arc::new(|p| FINDER.set_power(p)),
    };
    let running = state.running.clone();
    let listener = tokio::net::TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    // the peer address names who changed the config (airuleset#1448)
    axum::serve(
        listener,
        api::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown({
        let (running, screens) = (running.clone(), screens.clone());
        async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            tracing::info!("vdisplay: shutdown signal received");
            start_mark::take_back();
            // Stop the picture and sound now: the HTTP drain may wait on a live /api/ws.
            running.store(false, Ordering::Relaxed);
            screens.stop_all();
        }
    })
    .await?;
    running.store(false, Ordering::Relaxed);
    screens.stop_all();
    // The input threads may sit in the NDI finder for its whole window: they are not joined,
    // the outputs get a moment to close and the process exits (systemd sees a clean stop).
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(())
}
