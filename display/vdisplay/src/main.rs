//! `vdisplay`: the program display service (vstack#51).

use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;
use vdisplay::api::{self, AppState};
use vdisplay::config::Config;
use vdisplay::counters::{Counters, Rates};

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

fn load(path: &std::path::Path) -> Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            Config::from_json(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!("config {} missing: running on the defaults", path.display());
            Ok(Config::default())
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args = Args::parse();
    let config = load(&args.config)?;
    tracing::info!(
        "vdisplay {} starting: config {}, API on {}",
        env!("CARGO_PKG_VERSION"),
        args.config.display(),
        args.listen
    );
    let (tx, _rx) = watch::channel(config);
    let state = AppState {
        config: tx,
        config_path: args.config,
        counters: Arc::new(Counters::default()),
        rates: Arc::new(Mutex::new(Rates::default())),
    };
    tokio::spawn(api::run_rates(state.counters.clone(), state.rates.clone()));
    let listener = tokio::net::TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("binding {}", args.listen))?;
    axum::serve(listener, api::router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("vdisplay: shutdown signal received");
        })
        .await?;
    Ok(())
}
