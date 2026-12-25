use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::signal;
use tracing_subscriber::EnvFilter;

use camera_box::capture::VideoCapture;
use camera_box::config::{Config, DisplayConfig};
use camera_box::ndi::NdiSender;
use camera_box::ndi_display::{self, NdiDisplayConfig};
use camera_box::ndi_output::{Change as OutputChange, NdiOutput, OffWindows};
#[cfg(feature = "probe")]
use camera_box::probe::genlock::SubmitError;
use camera_box::start_mark;

/// #275b — one emitted frame's async cam1-burn work, handed capture thread → burn thread over
/// the bounded ring ([`camera_box::probe::genlock::BurnRing`]). `buf` is an OWNED copy of the
/// captured frame (the zero-copy mmap is only valid in the capture callback); all identity
/// fields are stamped on the CAPTURE thread at the genlock emit-gate instant — the monotonic
/// burn `frame_id`, the emit-instant `gen_ts_ns`, and `emit_timecode_100ns` (the EMITTED frame's
/// genlock boundary timecode) — so the burn thread re-derives NONE of them. The burn thread
/// renders the QR into `buf` and NDI-sends it with the carried timecode.
#[cfg(feature = "probe")]
struct BurnJob {
    buf: Vec<u8>,
    info: camera_box::capture::FrameInfo,
    run_id: u32,
    frame_id: u32,
    gen_ts_ns: i64,
    emit_timecode_100ns: i64,
    /// #279 FIX 3 — render the QR into `buf` before sending? `true` for a YUYV frame (the normal
    /// burn); `false` for a non-YUYV frame the v4l2 driver substituted — sent UNBURNED so a format
    /// substitution can never kill the cam1 feed (the QR burner assumes the YUYV byte layout).
    render_qr: bool,
    /// Issue 1387 slice 1a — the CURRENT frame's JPEG XS stamp (`None` on a starvation repeat,
    /// which stays NDI-only): the burn thread offers the BURNED `buf` to the JPEG XS link with it.
    jxs: Option<camera_box::probe::burn_jxs::BurnJxsOffer>,
}

/// Wall-clock time in ns (CLOCK_REALTIME — the DanteSync-disciplined clock the
/// cluster genlock aligns to). Used by the genlock decimation gate.
fn wall_clock_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts);
    }
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

/// #286 — monotonic clock time in ns (`CLOCK_MONOTONIC`, boot-relative). This is the same
/// clock domain the V4L2 UVC driver stamps on a dequeued capture buffer by default (the
/// `TIMESTAMP_MONOTONIC` flag), so reading it around [`wall_clock_ns`] gives the
/// monotonic->realtime offset the capture-based genlock stamp needs
/// ([`read_mono_wall_mono_ns`]). Mirrors `wall_clock_ns`'s exact `clock_gettime` pattern.
fn monotonic_clock_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

/// #286 / issue 1372 — the ONE clock read of the capture loop's monotonic->realtime stamp offset
/// (`genlock_stamp::capture_realtime_100ns`'s `mono_to_real_offset_100ns` input):
/// `CLOCK_MONOTONIC`, `CLOCK_REALTIME`, `CLOCK_MONOTONIC` back-to-back, `(mono before, wall,
/// mono after)` in ns. The bracket is judged by `camera_box::genlock_wall_step::wall_offset_ns`
/// (wider than its 100 us = the thread was preempted between the reads, never trusted). Taken
/// once before the first frame and once per captured frame, fed to
/// [`camera_box::genlock_stamp::StampOffset`], which re-samples at the 100-frame cadence and in
/// the frame the wall clock steps (a DanteSync date step).
fn read_mono_wall_mono_ns() -> (u64, u64, u64) {
    let mono_before = monotonic_clock_ns();
    let wall = wall_clock_ns();
    let mono_after = monotonic_clock_ns();
    (mono_before, wall, mono_after)
}

/// #685 follow-up (live-discovered 2026-07-11, deploying to cam1): the box's OS-level
/// hostname, via the `gethostname(2)` syscall — the SAME live value the `hostname` shell
/// command reports. Used to resolve the grabber model (see the call site in
/// `run_capture_loop`). The deployed fleet's `config.toml` does NOT set the optional
/// `hostname` field (confirmed live: it silently defaulted to the generic `"camera-box"`
/// string on cam1, so `capture_rate_health::grabber_model_for_hostname` could never match
/// a real CAM1-6 name and permanently fell back to the strict 1% tolerance — the exact
/// false-positive #685 set out to eliminate; cam1 was still self-heal-resetting on its own
/// normal ~61fps wobble minutes after the #685 binary was deployed, until this follow-up).
/// The OS-level hostname IS set correctly per-box by `scripts/setup-device.sh` (confirmed
/// live: cam1 -> `"CAM1"`), so query it directly instead of trusting the unpopulated
/// app-config field. Returns an empty string on any syscall failure (never panics) — the
/// caller falls back to `GrabberModel::Unknown` (the safe strict tolerance), same as an
/// unrecognized hostname.
fn os_hostname() -> String {
    // HOST_NAME_MAX is 64 on Linux; 256 leaves generous headroom without any real cost.
    let mut buf = [0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// Apply real-time optimizations to the current thread for lowest latency
/// Based on media-bridge's extreme low-latency settings
fn apply_realtime_optimizations() {
    // 1. Set real-time SCHED_FIFO scheduling with high priority
    apply_realtime_scheduling();

    // 2. Lock all memory to prevent page faults
    apply_memory_locking();

    // 3. Set CPU affinity (optional - pin to core 1)
    apply_cpu_affinity();
}

/// Raise the CURRENT (capture + NDI-emit) thread to SCHED_FIFO per-thread (issue 899
/// defect 2). Delegates to [`camera_box::affinity::set_current_thread_realtime`] so the
/// per-thread realtime decision lives in ONE tested place: the systemd unit no longer sets
/// a process-wide `CPUSchedulingPolicy=fifo` (which used to force EVERY thread to FIFO 50
/// on the isolated core), so the binary raises FIFO only on the hot path here; every other
/// thread stays SCHED_OTHER. Best-effort — needs CAP_SYS_NICE (the unit's setcap grants
/// `cap_sys_nice,cap_ipc_lock`), logs + continues on failure.
fn apply_realtime_scheduling() {
    camera_box::affinity::set_current_thread_realtime(
        camera_box::affinity::RtThreadRole::CaptureEmit,
    );
}

/// Lock all memory to prevent page faults during capture
fn apply_memory_locking() {
    unsafe {
        // MCL_CURRENT: Lock all pages currently mapped
        // MCL_FUTURE: Lock all pages that will be mapped in the future
        let result = libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE);

        if result == 0 {
            tracing::info!("Memory locked (mlockall) - no page faults possible");
        } else {
            tracing::warn!(
                "Could not lock memory (need CAP_IPC_LOCK). \
                Run: sudo setcap 'cap_sys_nice,cap_ipc_lock+ep' /usr/local/bin/camera-box"
            );
        }
    }
}

/// Pin the capture + NDI-emit hot thread to the isolated core (#289) so the
/// SCHED_FIFO grab runs ALONE on the `isolcpus`-reserved core, immune to the box
/// load on the general cores (USB kworkers, rsyslogd, ssh, the QR painter, ...).
/// The isolated core is derived from `/sys` — never hardcoded; see [`camera_box::affinity`].
fn apply_cpu_affinity() {
    camera_box::affinity::pin_capture_thread();
}

/// #528: fleet-wide default HDMI cameraman-preview source. camboxes have no keyboard/mouse and
/// the preview monitor gets physically moved between cameras during an event, so a per-box
/// static source table (the earlier #556 design) cannot work — every box previews the SAME
/// source unconditionally, and the existing ~1s DRM-connector poll (`ndi_display`) already
/// delivers "plug in -> shows preview, unplug -> stops, move the monitor to another box -> that
/// box shows it" for free. This is the interkom/return/talkback monitor cam1/cam2 already
/// showed before #556 — NOT the cameraman Multiview camera grid (owner correction, 2026-07-08).
/// #1362: this is only the PREFERRED name (the SNV strih, `STRIH-SNV (interkom)`); when it is
/// not on the LAN the display loop falls back to the one discovered `STRIH-<box> (interkom)`
/// output, so a strih swap never blackens every cameraman monitor again. Single-sourced in the
/// pure `camera_box::preview_source` module.
const DEFAULT_DISPLAY_SOURCE: &str = camera_box::preview_source::DEFAULT_PREVIEW_SOURCE;

/// #528: E2E-harness opt-out. When this env var is set (to any value), the display thread does
/// not start at all, freeing `/dev/fb0` for the QR painter (`scripts/rig-mode.sh test`). This
/// replaces the old "run camera-box with no --display flag" toggle now that the preview is
/// unconditional (a bare ExecStart used to mean no display thread at all; it no longer does).
const NO_DISPLAY_ENV: &str = "CAMERA_BOX_NO_DISPLAY";

/// #528: resolve which NDI display config (if any) camera-box should run this launch, given the
/// CLI `--display`/`--fb-device` flags, the optional `config.toml [display]` section, and the
/// E2E harness's `CAMERA_BOX_NO_DISPLAY` opt-out (checked first — it must win over everything
/// else so `rig-mode.sh test` can reliably free `/dev/fb0` for the QR painter). Precedence below
/// that mirrors the pre-existing CLI-overrides-config rule. Pure + unit-tested so the "no
/// --display flag and no [display] section" case is provably covered (the exact fleet gap #528
/// reported: cam1 had neither, so this function used to return `None` — no preview at all).
fn resolve_display_config(
    cli_source: Option<&str>,
    cli_fb_device: &str,
    config_display: Option<&DisplayConfig>,
    no_display_opt_out: bool,
) -> Option<NdiDisplayConfig> {
    if no_display_opt_out {
        return None;
    }
    if let Some(source) = cli_source {
        return Some(NdiDisplayConfig {
            source_name: source.to_string(),
            fb_device: cli_fb_device.to_string(),
            find_timeout_secs: 30,
        });
    }
    if let Some(display) = config_display {
        return Some(NdiDisplayConfig {
            source_name: display.source.clone(),
            fb_device: display.fb_device.clone(),
            find_timeout_secs: 30,
        });
    }
    // #528: no CLI flag, no config.toml [display] section — every cambox still previews the
    // fleet-wide default (the exact case that used to return None, the reported bug).
    Some(NdiDisplayConfig {
        source_name: DEFAULT_DISPLAY_SOURCE.to_string(),
        fb_device: cli_fb_device.to_string(),
        find_timeout_secs: 30,
    })
}

/// Simple USB video capture to NDI streaming appliance
#[derive(Parser, Debug)]
#[command(author, version = camera_box::build_id::VERSION, about, long_about = None)]
struct Args {
    /// Path to configuration file
    #[arg(short, long, default_value = "/etc/camera-box/config.toml")]
    config: PathBuf,

    /// Override video device path
    #[arg(short, long)]
    device: Option<String>,

    /// NDI source to display on HDMI (e.g., "STRIH-SNV (interkom)")
    #[arg(long = "display")]
    display_source: Option<String>,

    /// Framebuffer device for display output
    #[arg(long, default_value = "/dev/fb0")]
    fb_device: String,

    /// Enable debug logging
    #[arg(long)]
    debug: bool,

    /// #105 node 2 — cam1 GRAB-RECORD (TEST mode, OFF by default). Stream the gray8
    /// luma of each EMITTED frame to `tcp://HOST:PORT` (dev1, which encodes ffv1) so
    /// the recording-based 4-node verdict can decode cam1's grab WITHOUT an NDI tap.
    /// Normal operation is unaffected when unset; pulls in no decode deps.
    #[arg(long)]
    record_grab: Option<String>,

    /// #105 node 2 — path for the cam1 grab-timestamp sidecar CSV
    /// (`frame_index,grab_ts_ns`, CLOCK_REALTIME) written alongside --record-grab.
    /// Required when --record-grab is set; scp it back to dev1 after the run.
    #[arg(long, default_value = "/tmp/cam1-grab-ts.csv")]
    record_grab_ts: String,

    /// #289 — internal helper: route the USB capture-controller IRQ(s) onto the
    /// isolated core (writes /proc/irq/<n>/smp_affinity, needs root) then exit.
    /// Invoked by the systemd unit's ExecStartPre — not for interactive use.
    #[arg(long = "setup-irq-affinity")]
    setup_irq_affinity: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    // Initialize logging
    let filter = EnvFilter::new(camera_box::log_filter::directives(args.debug));
    tracing_subscriber::fmt().with_env_filter(filter).init();
    // vstack#101: an abort (cam7 18.12.2026: SIGABRT and not one line) says who and where
    if let Err(e) = camera_box::abort_trace::install() {
        tracing::warn!("abort trace: SIGABRT handler not installed: {e}");
    }

    // #289 — ExecStartPre helper: route the USB capture IRQ(s) onto the isolated
    // core, then exit (a oneshot before the main service process starts).
    if args.setup_irq_affinity {
        camera_box::affinity::setup_irq_affinity();
        return Ok(());
    }

    tracing::info!("vcapture {} starting...", camera_box::build_id::VERSION);

    // Load configuration
    let config = Config::load(&args.config)?;
    tracing::info!("Hostname: {}", config.hostname);

    // Determine device path. `None` = auto-detect, at each start of the capture side.
    let device = match args.device {
        Some(ref device) => Some(device.clone()),
        None if config.device == "auto" => None,
        // An explicitly-configured device path is used as-is (existing behaviour).
        None => Some(config.device_path()?),
    };

    // Determine display source (CLI overrides config overrides the #528 fleet-wide default).
    // The E2E harness opts out entirely via CAMERA_BOX_NO_DISPLAY (rig-mode.sh test), freeing
    // /dev/fb0 for the QR painter.
    let no_display_opt_out = std::env::var_os(NO_DISPLAY_ENV).is_some();
    if no_display_opt_out {
        tracing::info!(
            "NDI display disabled via {} (E2E harness mode)",
            NO_DISPLAY_ENV
        );
    }
    let display_config = resolve_display_config(
        args.display_source.as_deref(),
        &args.fb_device,
        config.display.as_ref(),
        no_display_opt_out,
    );

    // vstack#134: from here on SIGUSR1 (one double press) never ends the process, also while the
    // camera is off and no button thread runs.
    camera_box::preview_tap::install_preview_toggle_signal();
    let preview_switch = camera_box::preview_tap::PreviewSwitch::new();

    // vstack#106: what the cameraman preview does, served on video.json's `display`.
    let display_status = Arc::new(camera_box::display_status::DisplayStatus::following(
        Arc::clone(&preview_switch),
    ));

    // Issue 1540 slice 2 -- the cumulative video counters for dcontroller, served on
    // `:8896/video.json` by their own SCHED_OTHER thread. The capture loop folds each finished
    // 5-s window in (atomics, never per frame) and polls the JPEG XS window once a second.
    let video_counters = Arc::new(
        camera_box::cambox_video_stats::CamboxVideoCounters::with_display(Arc::clone(
            &display_status,
        )),
    );

    // Prefers the real OS-level hostname over the config's: see `os_hostname`.
    let resolved_hostname = {
        let os = os_hostname();
        if os.is_empty() {
            config.hostname.clone()
        } else {
            os
        }
    };

    // Issue 1387 -- the JPEG XS link beside NDI. OFF without a target: the config dcontroller saved
    // over `/api/config` (vstack#126), else CAMERA_BOX_JXS_TARGET=host:port.
    let jxs_env = camera_box::jxs_send::JxsSender::env_settings();
    let config_file: PathBuf = std::env::var_os(camera_box::config_api::FILE_ENV)
        .unwrap_or_else(|| camera_box::config_api::DEFAULT_FILE.into())
        .into();
    let camera_config = camera_box::config_api::Running::load(
        &config_file,
        camera_box::camera_config::CameraConfig::from_box(
            jxs_env.target.clone(),
            std::env::var("CAMERA_BOX_JXS_TARGET_NAME").ok().as_deref(),
            jxs_env.resend_hold_ms,
            jxs_env
                .options
                .as_ref()
                .map_or(camera_box::jxs_send::DEFAULT_AUTO_MAX_BPP, |o| o.bpp.max()),
            camera_box::jxs_link::camera_id_from_hostname(&resolved_hostname),
        ),
    );
    if let Some(e) = &camera_config.error {
        tracing::warn!("the camera's settings: {e} (vstack#126)");
    }
    tracing::info!(
        "camera config ({}): {:?} (vstack#126)",
        camera_config.source(),
        camera_config.config.jxs
    );

    // vstack#134: the API lives as long as the process; the capture side below comes and goes.
    let power = Arc::new(camera_box::capture_power::PowerApi::load(
        config_file.with_file_name(camera_box::capture_power::FILE_NAME),
        Arc::clone(&video_counters),
    ));
    let config_api = Arc::new(camera_box::config_api::ConfigApi::new(
        camera_config,
        config_file,
        None,
        Arc::clone(&video_counters),
    ));
    camera_box::cambox_video_http::start_from_env(
        camera_box::cambox_video_stats::NodeMeta::of_this_box(&resolved_hostname, &config.ndi_name),
        Arc::clone(&video_counters),
        Arc::clone(&config_api),
        Arc::clone(&power),
    );

    let side = CaptureSide {
        device,
        ndi_name: config.ndi_name.clone(),
        resolved_hostname,
        display_config,
        record_grab: args.record_grab.clone(),
        record_grab_ts: args.record_grab_ts.clone(),
        preview_switch,
        display_status,
        video_counters,
        jxs_env,
        config_api,
        power: Arc::clone(power.switch()),
        first_open: Arc::default(),
    };
    // the stop's own limit, for a run that hangs before it comes to its joins
    let stopping = Arc::clone(power.switch());
    std::thread::Builder::new()
        .name("stop-limit".into())
        .spawn(move || {
            if stopping.wait_overdue(STOP_LIMIT + std::time::Duration::from_secs(1)) {
                tracing::error!(
                    "the capture side did not stop, it hangs in its start or its end (vstack#134)"
                );
                stop_stuck(&stopping);
            }
        })?;
    let (ended, mut side_ended) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("capture-side".into())
        .spawn(move || {
            let mut screen = side
                .display_config
                .as_ref()
                .map(|d| camera_box::display::DarkScreen::new(&d.fb_device));
            let result = side.power.follow(
                |running| side.run(running),
                |first| {
                    if first {
                        side.first_open.forget();
                    }
                    if let Some(screen) = &mut screen {
                        screen.keep(first);
                    }
                },
            );
            let _ = ended.send(result); // main() went first: the process ends anyway
        })?;

    tokio::select! {
        signal = signal::ctrl_c() => signal?,
        result = &mut side_ended => {
            start_mark::take_back();
            return match result {
                Ok(Err(e)) => Err(e),
                Ok(Ok(ended)) => anyhow::bail!("the capture side ended ({ended:?})"),
                Err(_) => anyhow::bail!("the capture side's thread panicked"),
            };
        }
    }
    tracing::info!("Shutdown signal received");
    power.switch().close();
    if let Ok(Err(e)) = side_ended.await {
        tracing::warn!("the capture side ended with: {e:#}");
    }
    tracing::info!("vcapture stopped");
    Ok(())
}

/// How long the capture side gets to end, from the off: an NDI send and a finder pass fit, and a
/// name lookup that is answered. One against dead name servers can take longer (some 10 s a
/// server): that off ends by `stop_stuck`, in the same saved state.
const STOP_LIMIT: std::time::Duration = std::time::Duration::from_secs(15);

/// End the process of a capture side that did not stop: systemd starts it anew in the saved state.
/// On the way out anyway, that is a normal end. A start mark stays ([`start_mark`]): a display thread
/// that hangs in an NDI library is one of the reasons to get here.
fn stop_stuck(power: &camera_box::capture_power::PowerSwitch) -> ! {
    std::process::exit(if power.closed() {
        0
    } else {
        camera_box::capture_power::STOP_STUCK_EXIT_CODE
    })
}

/// The capture side: what runs while the camera is on (vstack#134), with what outlives one run.
struct CaptureSide {
    /// `None` = auto-detect.
    device: Option<String>,
    ndi_name: String,
    resolved_hostname: String,
    display_config: Option<NdiDisplayConfig>,
    record_grab: Option<String>,
    record_grab_ts: String,
    preview_switch: Arc<camera_box::preview_tap::PreviewSwitch>,
    display_status: Arc<camera_box::display_status::DisplayStatus>,
    video_counters: Arc<camera_box::cambox_video_stats::CamboxVideoCounters>,
    jxs_env: camera_box::jxs_send::EnvSettings,
    config_api: Arc<camera_box::config_api::ConfigApi>,
    power: Arc<camera_box::capture_power::PowerSwitch>,
    first_open: Arc<camera_box::first_open::FirstOpen>,
}

/// What one run started and its end waits for.
#[derive(Default)]
struct Started {
    threads: Vec<(&'static str, std::thread::JoinHandle<()>)>,
    /// The `ndi-send` thread was left in a send: the NDI name is still on the network.
    ndi_left: Arc<AtomicBool>,
}

impl CaptureSide {
    /// One run: up to `running` cleared, and all that it started gone. A part that does not end
    /// ends the process, so an off is never half an off: systemd starts it anew in the saved state.
    fn run(&self, running: &Arc<AtomicBool>) -> Result<()> {
        // as after a start: the strih picture, no press left over from the time off
        camera_box::preview_tap::take_preview_toggle_request();
        self.preview_switch.reset();
        camera_box::capture_power::sleep_while(running, self.first_open.pause());
        let mut started = Started::default();
        if let Err(e) = run_capture_loop(self, running, &mut started) {
            if running.load(Ordering::Relaxed) {
                return Err(e);
            }
            tracing::warn!("the camera was switched off while it started: {e:#}");
        }
        let join = |threads| {
            camera_box::capture_power::join_all(threads, self.power.stop_left(STOP_LIMIT))
        };
        let mut left = join(started.threads);
        // after the capture thread, which held the link
        if let Some(link) = self.config_api.detach() {
            left.extend(join(vec![("jpeg-xs link", link)]));
        }
        if started.ndi_left.load(Ordering::Relaxed) {
            left.push("ndi-send");
        }
        if !left.is_empty() {
            tracing::error!("the capture side did not stop, still running: {left:?} (vstack#134)");
            stop_stuck(&self.power);
        }
        self.video_counters.note_capture_stopped();
        tracing::info!("the capture side stopped (vstack#134)");
        Ok(())
    }
}

/// The camera's NDI sender, of the library that the config wants or the one that can be used.
/// `paced`: the genlock decimates the capture to `rate`.
fn open_ndi_sender(
    config_api: &camera_box::config_api::ConfigApi,
    name: &str,
    rate: camera_box::capture::FrameRate,
    paced: bool,
) -> Result<NdiSender> {
    let library = config_api.ndi_library();
    let mut sender = library.open(|library| NdiSender::with_library(library, name, rate))?;
    if let (_, Some(why)) = library.now() {
        tracing::warn!("NDI sender: {why} (vstack#154)");
    }
    if paced {
        sender.set_external_pacing(true);
    }
    Ok(sender)
}

fn run_capture_loop(
    side: &CaptureSide,
    running: &Arc<AtomicBool>,
    started: &mut Started,
) -> Result<()> {
    let CaptureSide {
        ndi_name,
        record_grab,
        record_grab_ts,
        preview_switch,
        display_status,
        video_counters,
        ..
    } = side;
    let resolved_hostname = side.resolved_hostname.clone();
    let device_path = match &side.device {
        Some(device) => device.clone(),
        // #828 — auto-detect with a slow, clearly-logged IN-PROCESS retry instead of bailing.
        // A box whose USB grabber is absent (removed / dead / not yet fitted) settles into a
        // quiet retry — one clear "no capture device — check the grabber" line per cycle — and
        // auto-recovers within one interval when a grabber (re-)appears, rather than exiting into
        // a ~3 s `Restart=always` storm (cam4 incident: NRestarts=27719). `RestartSec=3` stays
        // fast for a genuine mid-stream transient crash; the systemd StartLimit is only a
        // belt-and-braces cap on any OTHER runaway.
        None => match camera_box::no_device::wait_for_capture_device(
            camera_box::config::find_capture_device_opt,
            |time| camera_box::capture_power::sleep_while(running, time),
            || running.load(Ordering::Relaxed),
        ) {
            Some(device) => device,
            None => return Ok(()), // switched off meanwhile
        },
    };
    let device_path = device_path.as_str();

    // Issue 1501: the power button. A double press cycles the cameraman preview (the strih NDI
    // feed after every start, then the local camera, then layout 3, vstack#119). Its own thread
    // on every box.
    let preview_tap = camera_box::preview_tap::PreviewTap::new(Arc::clone(preview_switch));
    {
        let (p, r) = (Arc::clone(preview_switch), Arc::clone(running));
        started.threads.push((
            "power button",
            std::thread::spawn(move || camera_box::power_button::run_power_button_monitor(p, r)),
        ));
    }

    // Start display thread if configured (LOW PRIORITY - different core)
    if let Some(config) = side.display_config.clone() {
        let running_clone = Arc::clone(running);
        let tap = Arc::clone(&preview_tap);
        let status = Arc::clone(display_status);
        let library = Arc::clone(side.config_api.monitor_library());
        tracing::info!("Starting NDI display for source: {}", config.source_name);

        let display = std::thread::spawn(move || {
            // Apply low priority settings BEFORE doing anything
            ndi_display::apply_low_priority();

            if let Err(e) =
                ndi_display::run_display_loop(config, library, running_clone, tap, status)
            {
                tracing::error!("NDI display error: {}", e);
            }
        });
        started.threads.push(("display", display));
    }

    // #685/#728/#729 — resolve this box's grabber model ONCE, up front, BEFORE deciding which
    // v4l2 controls to enforce (colour policy, #729) and BEFORE the capture-rate self-heal
    // envelope (#685/#663) — both consumers now share ONE detection instead of drifting apart.
    // `Copy`, so it moves into the `'static` capture closure below for free.
    // #728 — best-effort RUNTIME detection: read the actual plugged-in card's V4L2 `card`
    // string. A physical card swap changes what's plugged in without changing the box's
    // hostname, so the static hostname->model table alone silently desyncs from reality the
    // moment a card moves (the 2026-07-12 cam1<->cam5 reshuffle). `query_card_name` is
    // best-effort (never fatal) — `resolve_grabber_model` falls back to the hostname
    // convention whenever detection is unavailable or unrecognized.
    let detected_card = camera_box::capture::query_card_name(device_path);
    let grabber_model = camera_box::capture_rate_health::resolve_grabber_model(
        &resolved_hostname,
        detected_card.as_deref(),
    );
    let hostname_model =
        camera_box::capture_rate_health::grabber_model_for_hostname(&resolved_hostname);
    if grabber_model != hostname_model {
        tracing::warn!(
            "grabber model MISMATCH: hostname '{}' convention says {}, but the plugged-in \
             card ({:?}) resolves to {} — using the RUNTIME-detected model (a physical card \
             swap changed what's on this box; #728/#729 never trust the stale hostname \
             mapping over live hardware)",
            resolved_hostname,
            hostname_model,
            detected_card,
            grabber_model
        );
    } else {
        tracing::info!(
            "grabber model: {} (hostname '{}', detected card: {:?})",
            grabber_model,
            resolved_hostname,
            detected_card
        );
    }

    // Open capture device at 1920x1080 @ 60fps.
    //
    // Select the V4L2 picture controls to ENFORCE at open (see `select_capture_controls`):
    // - `CAMERA_BOX_CAPTURE_CONTROLS` set -> that explicit override, regardless of model,
    // - else                              -> #729 zero-touch by default: NO controls at all
    //                                         unless `grabber_model` has a documented, proven
    //                                         need (ShadowCast 2's #296 grab-time grayscale-brick
    //                                         risk, or Elgato 4K S's #729-follow-up corrective
    //                                         saturation set for its own ISP tint). Plug-and-play
    //                                         for every other card — factory defaults, no
    //                                         ceremony.
    let env_spec = std::env::var("CAMERA_BOX_CAPTURE_CONTROLS").ok();
    let capture_controls: Vec<camera_box::capture::CaptureControl> =
        camera_box::capture::select_capture_controls(
            grabber_model,
            env_spec.as_deref(),
            record_grab.is_some(),
        );
    if capture_controls.is_empty() {
        tracing::info!(
            "no v4l2 capture controls to enforce at open (zero-touch: {} has no documented \
             need, or an explicit empty override) — #729",
            grabber_model
        );
    } else {
        tracing::info!(
            "enforcing {} certified v4l2 capture control(s) at open ({} documented need / \
             explicit override)",
            capture_controls.len(),
            grabber_model
        );
    }
    let mut capture = VideoCapture::open_with_controls(device_path, &capture_controls)?;
    if !running.load(Ordering::Relaxed) {
        return Ok(()); // switched off while the device opened
    }
    let (width, height) = capture.dimensions();
    let frame_rate = capture.frame_rate();
    tracing::info!("Capturing at {}x{}", width, height);
    #[cfg(target_os = "linux")]
    if let Some(t) = camera_box::usb_workers::keep_raised(Arc::clone(running)) {
        started.threads.push(("usb-workers", t));
    }

    // #663 — owned copy of the resolved device path for the self-heal USB reset (the capture
    // loop below runs on a `'static` thread closure, so the borrowed `device_path: &str`
    // parameter can't be captured directly).
    let device_path_owned = device_path.to_string();

    // Genlock #11: optionally emit NDI at a target broadcast rate, decimating the
    // faster capture onto DanteSync wall-clock boundaries, so a downstream
    // genlocked OBS (genlock_fifo) consumes exactly one frame per render tick =
    // zero loss. CAMERA_BOX_GENLOCK_FPS=30 makes a 60fps capture emit 30fps
    // wall-paced (matching a 1080p30 broadcast). Unset = send every captured
    // frame at the capture rate (legacy behavior).
    let genlock_fps: Option<u32> = std::env::var("CAMERA_BOX_GENLOCK_FPS")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&f| f > 0);
    let send_rate = match genlock_fps {
        Some(f) => {
            tracing::info!(
                "GENLOCK: emitting {} fps wall-paced (capture {}/{} fps)",
                f,
                frame_rate.numerator,
                frame_rate.denominator
            );
            camera_box::capture::FrameRate {
                numerator: f,
                denominator: 1,
            }
        }
        None => frame_rate,
    };

    // #1242 — per-camera NDI SEND stagger inside the genlock frame slot. All camboxes emit on
    // the same grid and (on the splitter rig) capture the same HDMI signal, so their ~300 KB
    // frames used to leave within ~1 ms of each other and overflow the strih-snv 2.5 GbE switch
    // port. Camera N now hands its frame to the NDI SDK (N-1) x STAGGER_US after its emit-gate
    // decision (see `send_stagger`'s module doc for the arithmetic, the clamp to the shorter of
    // the send and capture intervals, and the capture-loop budget guard). The emit grid and the
    // FLOOR-boundary timecode are untouched. One rule for every box: the number comes from the OS
    // hostname (CAM<N>); an unknown hostname or genlock off -> offset 0.
    let send_stagger = camera_box::send_stagger::plan(
        &resolved_hostname,
        genlock_fps,
        frame_rate.numerator,
        frame_rate.denominator,
    );
    if send_stagger.warn {
        tracing::warn!("{}", send_stagger.log_line);
    } else {
        tracing::info!("{}", send_stagger.log_line);
    }
    let send_stagger_offset = send_stagger.offset;

    // vstack#114 -- the newest frames for another process on this box (autofocus): the luma in
    // shared memory behind a unix socket. No reader = one atomic load per emitted frame.
    let mut frame_tap = camera_box::frame_tap_feed::FrameTapFeed::start(
        frame_tap::DEFAULT_SOCKET,
        width,
        height,
        camera_box::frame_tap_feed::group_id(
            &std::fs::read_to_string("/etc/group").unwrap_or_default(),
            camera_box::frame_tap_feed::READER_GROUP,
        ),
    );

    // Issue 1387 -- the JPEG XS link beside NDI, off without a target. With one the
    // `jxs-feed` + `jxs-send` threads on the off-capture cores encode the SAME emitted frame +
    // genlock timecode (two frames in flight) and send it slice by slice to that one receiver.
    let (jxs_hostname, jxs_env) = (resolved_hostname.clone(), side.jxs_env.clone());
    let jxs_on = Arc::clone(running);
    let jxs_feed = side.config_api.attach(|first| {
        camera_box::jxs_switch::start(
            first,
            Box::new(move |to| {
                let on = Arc::clone(&jxs_on);
                camera_box::jxs_send::JxsSender::start_camera_link(
                    to.target().as_deref(),
                    &jxs_hostname,
                    &jxs_env,
                    to.bpp_max,
                    to.resend_hold_ms,
                    (width, height),
                    move || on.load(Ordering::Relaxed),
                )
            }),
        )
    })?;
    let jxs_sender = Some(jxs_feed);

    // Issue 1592 -- the input format negotiated at the open (the 12.12 cam4 ran 1280x720 @ 25 from
    // its Teradek receiver and nothing outside the box could tell): the EVENT check grades it.
    video_counters.note_capture_format(width, height, frame_rate.numerator, frame_rate.denominator);
    let video_counters = Arc::clone(video_counters);

    // #174 cam1-capture render-time QR burn — TEST MODE ONLY. Gated behind
    // CAMERA_BOX_BURN_RUN_ID (mirrors the strih/stream DistroAV burn run_id env): when
    // UNSET the burn is OFF and the live NDI feed stays completely CLEAN (zero-copy send
    // untouched, no QR on the broadcast). When set, BEFORE NDIlib_send_send_video_v2 a
    // small QR carrying (run_id, per-emit frame_id, cam1-capture wall-clock gen_ts_ns) is
    // drawn into the EMITTED frame's bottom-center luma so the full chain cam1→strih→
    // stream pairs on a clean digital burn-id from the single stream recording. The burn
    // module is `probe`-feature-gated (kept out of the production binary); the e2e harness
    // deploys a probe-featured camera-box to cam1 for the test run.
    #[cfg(feature = "probe")]
    let burn_run_id: Option<u32> = std::env::var("CAMERA_BOX_BURN_RUN_ID")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&id| id > 0);
    #[cfg(feature = "probe")]
    if let Some(id) = burn_run_id {
        tracing::info!(
            "#174 CAM1-CAPTURE BURN ACTIVE (TEST MODE): run_id={} — bottom-center QR burned into the emitted frame (production feed is OFF unless CAMERA_BOX_BURN_RUN_ID is set)",
            id
        );
        // #275b: the async burn stamps each emitted frame's NDI timecode at the genlock
        // emit-gate boundary. Without genlock there is no boundary to align to (the timecode
        // falls back to the raw wall clock), so the measurement is only well-defined under
        // genlock. The E2E harness always sets GENLOCK_FPS; warn loudly if it didn't.
        if genlock_fps.is_none() {
            tracing::warn!(
                "#275b cam1 burn is ACTIVE without genlock (GENLOCK_FPS unset) — emitted-frame timecodes will NOT be boundary-aligned; enable genlock for a well-defined measurement"
            );
        }
    }

    if !running.load(Ordering::Relaxed) {
        return Ok(()); // switched off while the link's name was looked up
    }

    // Create NDI sender with configured name and the (genlock or capture) rate
    let open_ndi = {
        let (config_api, ndi_name) = (Arc::clone(&side.config_api), ndi_name.clone());
        let paced = genlock_fps.is_some();
        move || open_ndi_sender(&config_api, &ndi_name, send_rate, paced)
    };
    let ndi_on_at_start = side.config_api.ndi_output();
    let sender = if ndi_on_at_start {
        let sender = open_ndi()?;
        tracing::info!("NDI sender ready, streaming as '{}'", ndi_name);
        tracing::info!(
            "NDI send on its own thread (vstack#97): the capture thread hands each emitted frame over and never waits for a late NDI receiver"
        );
        Some(sender)
    } else {
        tracing::info!(
            "NDI output is off (ndi.output): no source '{ndi_name}' and no work for it (vstack#173)"
        );
        None
    };

    // #105 node 2 — cam1 grab recorder (TEST mode). Connect BEFORE the loop so the
    // dev1 ffmpeg listener is bound and the sidecar header is written; a connect
    // failure is fatal (the operator asked to record — don't silently NDI-only).
    let (grab_width, grab_height) = capture.dimensions();
    let grab_stride = capture.frame_info().stride;
    let mut grab_recorder = match record_grab {
        Some(dest) => {
            let rec = camera_box::grab_record::GrabRecorder::connect(
                dest,
                std::path::Path::new(record_grab_ts),
                grab_width,
                grab_height,
                grab_stride,
            )?;
            tracing::info!(
                "cam1 GRAB-RECORD active (#105 node 2): {} → {}",
                record_grab_ts,
                dest
            );
            Some(rec)
        }
        None => None,
    };

    // cam2→cam1 LOSS sidecar (TEST mode): when CAMERA_BOX_CAPTURE_STATS is set to a path,
    // the capture loop writes cam1's V4L2 capture-drop count there on shutdown. The
    // recording-verdict reads it as the cam2→cam1 loss (the camera leg — a dropped capture
    // = a lost frame), NOT a painter-tick optical compare. UNSET ⇒ no sidecar (production).
    let capture_stats_path: Option<String> = std::env::var("CAMERA_BOX_CAPTURE_STATS")
        .ok()
        .filter(|s| !s.is_empty());
    if let Some(p) = &capture_stats_path {
        tracing::info!(
            "cam2→cam1 LOSS sidecar active (TEST MODE): cam1 V4L2 capture-drop stats → {} on shutdown",
            p
        );
    }

    // #945 — capture-wedge self-watchdog. `VideoCapture::process_frame`'s blocking V4L2 dequeue
    // can wedge (never return) on a USB completion-handler fault, freezing the ENTIRE capture
    // loop below at that one call site — including every existing observability check
    // (capture_stall, capture_rate_health/selfheal, the 5s stats tick), all of which only run
    // once process_frame() returns. So the watchdog MUST live on a genuinely separate thread that
    // can never itself be blocked by the same dequeue: it polls a monotonic heartbeat the capture
    // loop updates immediately after every process_frame() call returns (Ok or Err — see
    // `capture_wedge`'s module doc for why that is content-agnostic and never fires on a genuine
    // no-signal condition), and forces a restart the moment that heartbeat has gone stale for
    // `capture_wedge::CAPTURE_WEDGE_THRESHOLD_S`.
    let wedge_heartbeat_ns = Arc::new(AtomicU64::new(0));
    let wedge_watchdog_epoch = std::time::Instant::now();
    // #944 — emit-liveness heartbeat, stamped by the capture loop ONLY when a good frame is
    // actually emitted (below). Disarmed until the first emit, so boot/NDI warmup never
    // false-fires — or until the first CORRUPTED buffer before any emit (vstack#104: a re-plugged
    // card delivering only corrupted buffers from its first dequeue stayed black forever). A
    // never-emits-from-boot box with nothing corrupted is #945's + the #747 preflight's domain. Polled by
    // the SAME watchdog thread, AFTER the #945 wedge check, so a true dequeue wedge is diagnosed
    // by #945 and only a capture-alive-but-emit-dead freeze trips this. See `emit_freeze`.
    let emit_liveness = Arc::new(camera_box::emit_freeze::EmitLiveness::default());
    {
        let heartbeat = Arc::clone(&wedge_heartbeat_ns);
        let emit_liveness_watchdog = Arc::clone(&emit_liveness);
        let running_watchdog = Arc::clone(running);
        let watchdog = std::thread::Builder::new()
            .name("capture-wedge-watchdog".into())
            .spawn(move || {
                let Some(trip) = camera_box::capture_watchdog::watch(
                    &running_watchdog,
                    camera_box::capture_watchdog::POLL,
                    || wedge_watchdog_epoch.elapsed().as_nanos() as u64,
                    &heartbeat,
                    &emit_liveness_watchdog,
                ) else {
                    return; // the run ended
                };
                tracing::error!("{}", trip.message());
                // Wedged, the capture loop's own dequeue never returns; frozen, the sender may be
                // owned by the burn thread: no graceful teardown is reachable from here. systemd's
                // Restart=always tears the sender down (source goes gone, not frozen) and brings
                // the process back up against a fresh device open.
                start_mark::take_back();
                std::process::exit(trip.exit_code());
            })?;
        started.threads.push(("capture-wedge-watchdog", watchdog));
    }

    // The capture loop on a thread of its own, a new one each run: it pins itself and goes FIFO.
    let running_capture = Arc::clone(running);
    let ndi_left = Arc::clone(&started.ndi_left);
    // #944 — the capture loop stamps this on every actual emit; `wedge_watchdog_epoch` (Copy)
    // moves into the closure so both the stamp here and the watchdog poll share one epoch.
    let emit_liveness_capture = Arc::clone(&emit_liveness);
    let first_open = Arc::clone(&side.first_open);
    let power = Arc::clone(&side.power);
    let preview_tap_capture = Arc::clone(&preview_tap);
    let capture_thread = std::thread::Builder::new().name("capture".into());
    let config_api = Arc::clone(&side.config_api);
    // this thread made the NDI sender
    let at_the_start = camera_box::ndi_library_choice::AtTheStart::this_thread();
    let capture_handle = capture_thread.spawn(move || {
        // Apply real-time optimizations BEFORE entering the capture loop
        apply_realtime_optimizations();

        let mut frame_count: u64 = 0; // frames captured this report window
        let mut emit_count: u64 = 0; // frames actually sent to NDI this window
        let mut last_report = std::time::Instant::now();
        // Issue 1540 -- the last JPEG XS window poll (once a second, below).
        let mut last_jxs_poll = std::time::Instant::now();
        // #1200 — capture-side byte-identical dupe fraction for the latch-halving detector. Counted
        // per 5s report window (reusing the SAME #889 content_hash, no change to the decimation
        // gate) and fed to the tracker in the report block; reset with frame_count. prev_capture_hash
        // PERSISTS across windows (a window-boundary frame can be a dupe of the previous window's
        // last captured frame).
        let mut prev_capture_hash: Option<u64> = None;
        let mut window_dupe_captures: u64 = 0;
        let mut window_total_captures: u64 = 0;
        // #707 B1 — per-second emit/capture ring. A MONOTONIC epoch (never the wall clock — this
        // ticket is about DanteSync wall-clock seams) buckets emit/capture into 1-second slices so a
        // sub-5s emit pause (the #707 freeze) surfaces instead of averaging into the 5s report.
        let ring_epoch = std::time::Instant::now();
        let mut emit_ring = camera_box::emit_rate_ring::EmitRateRing::new(
            camera_box::emit_rate_ring::DEFAULT_RING_SECONDS,
        );
        // #752 — coalesce the per-gate-call emit-gate-skip WARN (previously ~10/s on a skipping
        // box → rsyslogd 37% + journald 15% CPU on the 3-core boxes, a starvation feedback loop)
        // into ONE aggregated WARN per 5s Streaming report. The per-skip detail is accumulated
        // here and drained on the report tick below.
        let mut emit_skip_log = camera_box::emit_skip_log::EmitGateSkipLog::new();

        // #299 — colour-capture metric: sample chroma once per CHROMA_SAMPLE_FRAMES
        // captured frames (≈1 Hz at 60 fps) and log alongside the 5-second fps report.
        // A grayscale log line ("grayscale (source likely monochrome)") is the automatic
        // regression signal that replaces the previous "look at it and wonder" method.
        // `None` until the first sample lands, so a cold-start report never logs a
        // false "grayscale" reading from an uninitialised (0,0).
        let mut last_chroma: Option<(f32, f32)> = None;
        // #1079 — the per-frame spatial-roughness metric sampled alongside `last_chroma`,
        // so the `capture chroma:` line can carry a `rough=` term the dev1 splitter-port
        // watchdog reads to catch the Elgato purple-noise no-signal mode (colourful but
        // unstructured) that the colour/grayscale label alone misses. `None` until the
        // first sample lands (in lockstep with `last_chroma`).
        let mut last_roughness: Option<f32> = None;
        // Issue 1430 -- the raw luma levels sampled on the same frame as `last_chroma`.
        let mut last_luma: Option<camera_box::luma_levels::LumaLevels> = None;
        let mut chroma_frame_ctr: u32 = 0;

        // #656 — capture-delivery-rate health: consecutive-breach counter for the pure
        // `capture_rate_health` decision, checked against the device's NEGOTIATED capture rate
        // (`frame_rate`, read once above at capture-open time) every ~5s report window below.
        let mut consecutive_rate_breaches: u32 = 0;
        let configured_capture_fps: f64 =
            frame_rate.numerator as f64 / frame_rate.denominator.max(1) as f64;
        // #685 — this box's model-specific capture-rate deviation tolerance (percent); see
        // `capture_rate_health::tolerance_pct_for_model`. Only the CAPTURE-side (#656/#663)
        // check below uses this — the EMIT-side (#666) health check just below stays on its own
        // model-agnostic tolerance, since the emit-side invariant (60.00 fps on the DanteSync
        // tick, zero loss) is unaffected by capture-side wobble and stays strict by design.
        let capture_rate_tolerance_pct =
            camera_box::capture_rate_health::tolerance_pct_for_model(grabber_model);
        // #717 — SUSTAINED-band capture-rate health: a SEPARATE, narrower consecutive-breach
        // counter/tolerance for a deviation that stays comfortably inside the wide jitter-band
        // tolerance above (#685's correct-for-short-bursts widening, which #717 leaves
        // unchanged). The SAME streak is checked against TWO thresholds below (#971): confirmed
        // at 60s (`SUSTAINED_WARN_WINDOWS`) it is informational-only; once it also reaches the
        // much longer `CHRONIC_SUSTAINED_WARN_WINDOWS` (15 min) bar it trips self-heal too. One
        // shared counter (not two) is deliberate — both checks are fed the exact SAME
        // `sustained_deviant` flag from the exact same starting state, so a second counter would
        // always equal this one; checking one streak against two thresholds is simpler and can
        // never silently drift out of sync with itself. See `capture_rate_health::
        // sustained_tolerance_pct_for_model`'s doc and `capture_rate_selfheal::
        // should_trigger_selfheal`'s doc for the full root-cause -> approach writeup.
        let mut consecutive_sustained_breaches: u32 = 0;
        let sustained_rate_tolerance_pct =
            camera_box::capture_rate_health::sustained_tolerance_pct_for_model(grabber_model);
        // #666 — emit-vs-capture health: consecutive-breach counter for the SAME pure
        // `capture_rate_health` decision, but checked against the configured genlock SEND rate
        // (`send_fps`, below) instead of the negotiated capture rate — catches a defect in the
        // emit/genlock-gate path even while capture itself stays perfectly healthy.
        let mut consecutive_emit_breaches: u32 = 0;

        // #663 — self-heal: set (instead of calling `std::process::exit` immediately) once a USB
        // reset attempt has run, so the loop below stops via the NORMAL `running_capture` flag
        // and falls through to the EXISTING shutdown cleanup (burn ring drain, grab-recorder
        // flush, burn-thread join, capture-stats sidecar write) before the process actually
        // exits. A raw mid-loop `process::exit` would skip all of that — harmless in plain
        // production, but it would truncate an in-flight `--record-grab` E2E recording if a
        // self-heal fires mid-test (review finding, #663).
        let mut pending_self_heal_exit_code: Option<i32> = None;

        // #1128 — fast-capture grabber STUCK detector (ShadowCast ~62.5 fps + persistent
        // corrupted). Keys on the COMBINED signature (over-rate AND persistent corrupted, both
        // sustained), which the existing #656/#971 bands miss: the jitter band is deliberately
        // wide for ShadowCast (never fires at 62.5) and the chronic band waits 15 min, while the
        // corrupted-frame counter feeds no decision at all. The corrupted band is the
        // discriminator so a benign over-rate wobble (0 corrupted, absorbed by the decimation
        // gate) never fires. On a STUCK verdict the `#1128 grabber STUCK` marker is ALWAYS logged
        // (the dev1 alert watchdog greps it); the actual USB re-auth reuses the SAME #663
        // rate-limited path but is gated OFF by default — set CAMERA_BOX_GRABBER_STUCK_SELFHEAL=1
        // to enable live re-auth (a deliberate opt-in, so enabling it on the rig is a supervised
        // step). Fed one sample per 5 s report window below.
        let mut grabber_stuck_tracker = camera_box::grabber_stuck::GrabberStuckTracker::new();
        let grabber_stuck_selfheal_enabled = std::env::var("CAMERA_BOX_GRABBER_STUCK_SELFHEAL")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        // #1193 — sustained OVER-RATE detector (the 3rd self-heal trigger). Keys on the COMBINED
        // signature over-rate (a majority of the cap-1s buckets >= 61) AND dupe-victim shed churn,
        // both sustained ~5 min — the state whose manual USB re-auth cure decays in ~2h, which the
        // #656/#971 bands (wide jitter tolerance / decoupled sustained) and the #1128 STUCK band
        // (requires corrupted frames) all miss. The churn band is the discriminator (a benign
        // over-rate wobble sheds 0). On OverRate the `#1193 grabber OVER-RATE` marker is ALWAYS
        // logged (report-only); the actual USB re-auth reuses the SAME shared self-heal throttle
        // path but is gated OFF by default — set CAMERA_BOX_GRABBER_OVERRATE_SELFHEAL=1 to enable
        // live re-auth (a deliberate opt-in, canary-armed on cam2 as a supervised step) — AND a
        // 30-min per-trigger cooldown floor guards it beyond the shared throttle. Fed one sample
        // per 5 s report window below.
        let mut over_rate_tracker = camera_box::capture_overrate::CaptureOverRateTracker::new();
        let over_rate_selfheal_enabled = std::env::var("CAMERA_BOX_GRABBER_OVERRATE_SELFHEAL")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        // #1200 — cam3 ShadowCast LATCH-HALVING detector: the 4th self-heal trigger. Keys on the
        // capture-side byte-identical dupe FRACTION (healthy 30fps-into-60fps ~0.5, latch-halved
        // ~0.75), the blind spot the #1193 over-rate (0 over-rate, 0 shed churn) and #1128 STUCK
        // (0 corrupted) triggers both miss. On Halved the `#1200 grabber LATCH-HALVING` marker is
        // ALWAYS logged (report-only, no I/O); the actual USB re-auth reuses the SAME shared
        // self-heal throttle path but is gated OFF by default — set CAMERA_BOX_GRABBER_HALVING_SELFHEAL=1
        // to enable it (a deliberate opt-in; the re-auth cure is UNPROVEN for latch-halving, so the
        // marker's detection value is the primary deliverable) — AND a 30-min per-trigger cooldown
        // floor guards it beyond the shared throttle. Fed one sample per 5 s report window below.
        let mut latch_halving_tracker =
            camera_box::capture_latch_halving::CaptureLatchHalvingTracker::new();
        let latch_halving_selfheal_enabled = std::env::var("CAMERA_BOX_GRABBER_HALVING_SELFHEAL")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        // #1311 — the #656/#971 capture-rate self-heal USB reset is now env-gated too, the LAST of
        // the four triggers to get a gate (default OFF = ALERT-ONLY). On a box running
        // bkshading-relay, the relay's gphoto2 PTP polling starves the grabber on the SHARED xHCI
        // root hub (which also carries the boot stick + the PTP camera, issue 1309/1311 Finding
        // 1/2), so the capture-rate band confirms a FALSE "dying grabber" and the reset
        // re-enumerates the whole hub — collateral that can drop the boot stick off the bus. When
        // unset, attempt_self_heal logs the #663 ALERT-ONLY suppressed line and never calls
        // perform_usb_reset; the genuine dying-grabber case is already covered by the dev1
        // attribution watchdog (#895/#1128) + the E2E leg-health gate. A box that needs the reset
        // sets CAMERA_BOX_CAPTURE_RATE_SELFHEAL=1 in its genlock.conf drop-in. The other three
        // triggers pass enabled=true (already gated at their own call sites), so byte-unchanged.
        let capture_rate_selfheal_enabled = std::env::var("CAMERA_BOX_CAPTURE_RATE_SELFHEAL")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

        // #275b — async cam1 capture-burn pipeline. When the burn is active (probe +
        // CAMERA_BOX_BURN_RUN_ID), move the single NDI sender to a dedicated burn thread and hand
        // each emitted frame off over a bounded ring, so the heavy per-frame QR render no longer
        // runs on the emit loop (which capped cam1 at 30 fps). Otherwise the sender stays on the
        // capture thread (production / non-burn zero-copy path, unchanged). `capture_sender` holds
        // the sender so it can be `take`n into the burn thread. `burn_ids` is the monotonic
        // per-EMITTED-frame burn id, drawn once per emit on this thread to keep the burn id ↔
        // emitted-frame mapping strictly 1:1. `send_fps` is the genlock rate used for the
        // gate-instant emitted-frame timecode (0 ⇒ genlock off, a degenerate no-op) — used by
        // BOTH the probe burn path and the #286 production capture-based timecode below.
        let send_fps: u32 = genlock_fps.unwrap_or(0);
        // #286 / issue 1372 — the monotonic->realtime clock offset the capture-based genlock stamp
        // maps through (`genlock_stamp::StampOffset`): seeded here (before the first frame) from one
        // bracketed read, then fed one per captured frame inside the loop, so a realtime clock step
        // (a DanteSync date step) reaches the stamps within one frame and a slew never skews them.
        let mut stamp_offset = {
            let (mono_before, wall, mono_after) = read_mono_wall_mono_ns();
            camera_box::genlock_stamp::StampOffset::seed(mono_before, wall, mono_after)
        };
        #[cfg(feature = "probe")]
        let mut burn_ids = camera_box::probe::genlock::BurnFrameIdSource::default();
        #[cfg(feature = "probe")]
        let mut capture_sender: Option<NdiSender> = sender;
        // Issue 1387 slice 1a — in burn mode the JPEG XS link moves to the burn thread with the
        // NDI sender (below), so it is offered the BURNED frame; otherwise it stays here and the
        // capture loop offers the raw frame, as in every production build.
        #[cfg(feature = "probe")]
        let mut jxs_sender = jxs_sender;
        #[cfg(feature = "probe")]
        let mut burn_ring: Option<camera_box::probe::genlock::BurnRing<BurnJob>> = None;
        #[cfg(feature = "probe")]
        let mut burn_handle: Option<std::thread::JoinHandle<()>> = None;
        // #280 — bounded pool of reusable frame buffers for the async cam1-burn copy. The capture
        // thread takes a buffer here (reuse, or alloc only when empty), copies the emitted frame in,
        // and submits; the burn thread returns it after the NDI send. Replaces the per-frame ~4MB
        // `to_vec` allocation churn at up to 60 fps with recycled buffers (no order/mapping change).
        #[cfg(feature = "probe")]
        let burn_pool = Arc::new(camera_box::probe::genlock::BufferPool::new(
            camera_box::probe::genlock::BURN_POOL_CAP,
        ));
        #[cfg(feature = "probe")]
        if burn_run_id.is_some() {
            // #279 FIX 2 — hand the burn ring the capture loop's `running` flag so a full-ring
            // submit is interruptible on shutdown (never wedges the capture thread).
            let (ring, rx) =
                camera_box::probe::genlock::burn_ring::<BurnJob>(Arc::clone(&running_capture));
            // #280 — the burn thread's handle on the buffer pool: it returns each frame's buffer
            // here after the NDI send so the capture thread can refill it instead of reallocating.
            let burn_pool_consumer = Arc::clone(&burn_pool);
            // `None` with the NDI output off (vstack#173): the burned frame goes to JPEG XS only.
            // The burn thread reads that setting at the start and does not follow it.
            let mut burn_sender = capture_sender.take();
            // Issue 1387 slice 1a — the JPEG XS link moves to the burn thread too: the capture
            // loop's raw offer then finds `None`, and the burn thread offers each CURRENT frame
            // after its QR is drawn and before its NDI send (the strih programs the JPEG XS
            // inputs, so the E2E reads the camera burn there). The starvation repeats stay
            // NDI-only, like the production offer. The link's `offer` never blocks.
            let burn_jxs_link = jxs_sender.take();
            if burn_jxs_link.is_some() {
                tracing::info!(
                    "jxs send: burn mode -- the JPEG XS link, when it is on, is offered the BURNED frame on the cam1-burn thread, after the QR and before the NDI send; the starvation repeats stay NDI-only (issue 1387)"
                );
            }
            // #279 FIX 4 — whether genlock paces the pipeline. ON: the capture thread already
            // gated each emit to a wall-clock boundary and stamped its timecode, so the burn
            // thread sends verbatim (no re-derivation/sleep → no queue jitter in the pacing).
            // OFF (manual burn run): nothing decimates, so the burn thread must restore the old
            // self-pacing send (wait to the sender-rate boundary + stamp that boundary timecode).
            let burn_external_pacing = genlock_fps.is_some();
            let handle = std::thread::Builder::new()
                .name("cam1-burn".into())
                .spawn(move || {
                    // #289 — in burn mode (probe/E2E) the NDI sender lives HERE, so this thread is
                    // the EMIT hot path. Pin it explicitly to the isolated core (issue point 1:
                    // capture + EMIT → isolated core) rather than relying on the affinity it
                    // inherits from the capture thread — same core, but explicit + robust to any
                    // future spawn-order change.
                    camera_box::affinity::pin_capture_thread();
                    // issue 899 defect 2: in burn mode this thread is the EMIT hot path (the NDI
                    // sender lives here), so raise SCHED_FIFO PER THREAD — it used to inherit FIFO
                    // from the retired process-wide CPUSchedulingPolicy, now dropped from the unit.
                    // Only THIS thread is raised; auxiliary threads stay SCHED_OTHER.
                    camera_box::affinity::set_current_thread_realtime(
                        camera_box::affinity::RtThreadRole::CaptureEmit,
                    );
                    // Burn thread: (optionally) render the QR into the copied frame + NDI-send it in
                    // receive (= emit) order. Ends when the capture loop drops the ring (shutdown).
                    camera_box::probe::genlock::run_burn_ring(rx, |mut job: BurnJob| {
                        // #279 FIX 3 — render the QR ONLY for a YUYV frame; a substituted non-YUYV
                        // frame is sent UNBURNED (never dropped, so the feed can't go dead).
                        let payload =
                            job.render_qr
                                .then_some(camera_box::probe::payload::Payload {
                                    run_id: job.run_id,
                                    frame_id: job.frame_id,
                                    gen_ts_ns: job.gen_ts_ns,
                                });
                        // Issue 1387 slice 1a — the QR into `buf`, THEN the burned `buf` to the
                        // JPEG XS link (the current frame only, a link that is on), then the NDI
                        // send below of the same bytes.
                        camera_box::probe::burn_jxs::burn_then_offer_jxs(
                            &mut job.buf,
                            &job.info,
                            payload.as_ref(),
                            burn_jxs_link.as_ref().zip(job.jxs.as_ref()),
                        );
                        let Some(burn_sender) = burn_sender.as_mut() else {
                            burn_pool_consumer.put(job.buf);
                            return;
                        };
                        let send_result = if burn_external_pacing {
                            // Genlock on: send with the gate-stamped emitted-frame timecode.
                            burn_sender.send_frame_data_with_timecode(
                                &job.buf,
                                job.info.width,
                                job.info.height,
                                job.info.fourcc,
                                job.info.stride,
                                job.emit_timecode_100ns,
                            )
                        } else {
                            // #279 FIX 4 — genlock off (manual burn): restore the old self-pacing
                            // send. send_frame_data waits to the sender-rate boundary and stamps
                            // that boundary timecode (external_pacing was left false on the sender),
                            // so a manual burn launch emits paced, boundary-aligned frames as before.
                            burn_sender.send_frame_data(
                                &job.buf,
                                job.info.width,
                                job.info.height,
                                job.info.fourcc,
                                job.info.stride,
                            )
                        };
                        if let Err(e) = send_result {
                            // #279 FIX 5 — full context on every error path: identify the frame
                            // (frame_id/run_id) and use Debug ({:?}) so the error chain is kept.
                            tracing::error!(
                                "#275b cam1-burn thread NDI send failed: frame_id={} run_id={} err={:?}",
                                job.frame_id,
                                job.run_id,
                                e
                            );
                        }
                        // #280 — the frame is sent; return its buffer (with its ~4MB capacity) to
                        // the pool so the capture thread refills it instead of allocating a new one.
                        burn_pool_consumer.put(job.buf);
                    });
                })
                .expect("spawn cam1-burn thread");
            burn_ring = Some(ring);
            burn_handle = Some(handle);
        }

        // vstack#97 item 5 — PRODUCTION: the NDI sender lives on its own `ndi-send` thread. The
        // capture thread copies each emitted frame into a pooled buffer and hands it over without
        // waiting, so a late NDI receiver (PP 18.12.2026: shading's service on strih-pp) costs
        // only NDI frames, never a captured frame or the JPEG XS program path. In burn mode the
        // cam1-burn thread owns the sender and there is no hand-off.
        // vstack#173 — it follows `ndi.output` too: without a sender the hand-off takes no frame.
        #[cfg(feature = "probe")]
        let production_output = burn_handle
            .is_none()
            .then(|| NdiOutput::new(capture_sender.take()));
        #[cfg(not(feature = "probe"))]
        let production_output = Some(NdiOutput::new(sender));
        let mut ndi_windows = OffWindows::new(ndi_on_at_start);
        let ndi_config = Arc::clone(&config_api);
        let mut ndi_send_handle: Option<std::thread::JoinHandle<()>> = None;
        let ndi_handoff = match production_output {
            Some(production_output) => {
                let (handoff, rx) =
                    camera_box::ndi_send_thread::channel::<camera_box::capture::FrameInfo>();
                rx.take_frames(ndi_on_at_start);
                let handle = camera_box::ndi_send_thread::spawn(
                    rx,
                    || {
                        let (general, capture, _) = camera_box::affinity::off_capture_split();
                        // vstack#97: the capture core at FIFO 45, never FIFO on the general
                        // cores, where the JPEG XS threads run SCHED_OTHER
                        let pinned = match camera_box::ndi_send_thread::ndi_send_cores(capture) {
                            Some(cores) if camera_box::affinity::pin_current_thread_to(&cores) => {
                                tracing::info!(
                                    "vstack#97 ndi-send thread pinned to the capture core {cores:?} (general={general:?})"
                                );
                                true
                            }
                            Some(cores) => {
                                tracing::warn!(
                                    "vstack#97 could not pin the ndi-send thread to the capture core {cores:?}; it stays SCHED_OTHER on its cores"
                                );
                                false
                            }
                            None => {
                                tracing::info!(
                                    "vstack#97 no capture core: the ndi-send thread stays SCHED_OTHER on its cores (general={general:?})"
                                );
                                false
                            }
                        };
                        let fifo = camera_box::ndi_send_thread::ndi_send_fifo(
                            pinned,
                            camera_box::affinity::read_kernel_is_preempt_rt(),
                        );
                        if let Some(prio) = fifo {
                            if camera_box::affinity::set_current_thread_fifo_reset_on_fork(prio) {
                                tracing::info!(
                                    "vstack#97 ndi-send thread SCHED_FIFO prio {prio} (below the capture and PREEMPT_RT IRQ threads)"
                                );
                            } else {
                                tracing::warn!(
                                    "vstack#97 could not set the ndi-send thread to SCHED_FIFO prio {prio} (need CAP_SYS_NICE); it stays SCHED_OTHER"
                                );
                            }
                        }
                    },
                    production_output,
                    |output: &mut NdiOutput<NdiSender>, buf, info, tc| {
                        // #286 — the CAPTURE-based genlock timecode (or a repeat's own boundary)
                        // is stamped as handed over, never re-derived at send time.
                        let Some(sender) = output.sender() else {
                            return; // no frame is taken without one
                        };
                        if let Err(e) = sender.send_frame_zero_copy(buf, *info, tc) {
                            tracing::error!("Failed to send frame: {}", e);
                        }
                    },
                    move |output: &mut NdiOutput<NdiSender>| {
                        // vstack#173 — the config wants the output on or off: the receivers lose
                        // the source or find it again, the capture and JPEG XS go on.
                        let open = || at_the_start.run(&open_ndi);
                        match output.follow(
                            config_api.ndi_output(),
                            std::time::Instant::now(),
                            open,
                        ) {
                            Some(OutputChange::On) => {
                                tracing::info!("NDI output: on (vstack#173)");
                            }
                            Some(OutputChange::Off) => {
                                config_api.ndi_library().stopped();
                                tracing::info!(
                                    "NDI output: off, the source is gone from the network (vstack#173)"
                                );
                            }
                            Some(OutputChange::Failed(e)) => tracing::warn!(
                                "NDI output: on, but there is no sender, tried again in {} s: {e:#} (vstack#173)",
                                camera_box::ndi_output::TRY_AGAIN.as_secs()
                            ),
                            None => {}
                        }
                        let Some(sender) = output.sender() else {
                            return false;
                        };
                        // vstack#154 — the config wants another library: go over to it. The
                        // receivers are without a picture for about a second, the capture and
                        // JPEG XS go on.
                        let change = |to: camera_box::camera_config::Library| {
                            let change = || sender.change_library(to);
                            at_the_start.run(change)
                        };
                        match config_api.ndi_library().follow(change) {
                            Some((to, Ok(()))) => {
                                tracing::info!("NDI sender: now with {} (vstack#154)", to.name());
                            }
                            Some((to, Err(e))) => tracing::warn!(
                                "NDI sender: {} cannot be used: {e:#} (vstack#154)",
                                to.name()
                            ),
                            None => {}
                        }
                        // #297 — re-announce the NDI sender if the host's usable network changed
                        // (boot race / link flap), so the NDI finders rediscover this box.
                        // Throttled inside to REANNOUNCE_POLL_INTERVAL; a stable network is a
                        // no-op.
                        if let Err(e) = sender.maybe_reannounce() {
                            tracing::warn!("#297 NDI sender re-announce check failed: {}", e);
                        }
                        true
                    },
                )
                .expect("spawn ndi-send thread");
                ndi_send_handle = Some(handle);
                Some(handoff)
            }
            None => None,
        };

        // Genlock decimation state: emit the first capture at/after each target
        // wall-clock boundary, skip the rest. interval_ns 0 => decimation off.
        let out_interval_ns: u64 = genlock_fps
            .map(|f| 1_000_000_000u64 / f as u64)
            .unwrap_or(0);
        // (#889) dupe-preferring decimation: owns the boundary + content-dupe-preference
        // bookkeeping (replaces the bare `next_boundary_ns` local) so a fast/over-rate
        // grabber's own internal-buffer repeat is preferentially shed over the genuine unique
        // tick next to it. See `camera_box::dupe_decimation`'s module doc for the full mechanism.
        let mut decimation_gate = camera_box::dupe_decimation::DecimationGate::new();
        // Issue 1367 D2 — the capture phase tracker (`camera_box::capture_phase`): a slot-edge
        // crossing costs one duplicate or one missing slot, never a burst of random flips.
        let mut capture_phase = camera_box::capture_phase::CapturePhase::new();
        // vstack#93 -- the pictures missing in the capture timestamps beyond the sequence gaps
        // (the loss video.json serves; the tracker's hidden drops are a stamping heuristic).
        let mut picture_gaps =
            camera_box::picture_gaps::PictureGaps::new((frame_rate.numerator > 0).then(|| {
                1e9 * f64::from(frame_rate.denominator) / f64::from(frame_rate.numerator)
            }));
        // #1242 — how long the PREVIOUS emitted iteration slept for its send stagger (ms). The
        // sleep shortens the next V4L2 dequeue wait, so the #1131 buffered-queue signal adds it
        // back (`send_stagger::idle_wait_ms`); taken (reset) once per loop iteration, BEFORE the
        // dequeue it shortened. `stagger_window` is the per-5 s slept/skipped/work accounting.
        let mut last_stagger_sleep_ms: f64 = 0.0;
        let mut stagger_window = camera_box::send_stagger::StaggerWindow::default();

        while running_capture.load(Ordering::Relaxed) {
            // #707 B1 — snapshot the emit counter before the frame closure so the per-second ring
            // can attribute exactly this frame's emit (0 or 1) after it returns.
            let emit_before = emit_count;
            // #944 — did THIS iteration DISPATCH a good frame to NDI (handed to the `ndi-send`
            // thread, vstack#97 item 5, or a queued burn job)? This is the emit-liveness signal,
            // distinct from `emit_count`. A hand-off counts as dispatched: an NDI-only stall must
            // not restart the camera (JPEG XS keeps running); a send that never returns is the
            // `ndi-send` wedge check's (exit 82). Reset per iteration; set only on a dispatch.
            let mut frame_dispatched = false;
            // #1167 — snapshot the corrupted-buffer counter before process_frame. A corrupted
            // buffer (V4L2_BUF_FLAG_ERROR / short) is DROPPED inside process_frame BEFORE the
            // callback (capture.rs), so it never reaches decimation_gate.poll below: at an over-rate
            // that removes a would-be-emitted GOOD frame from the stream, and the over-rate shed
            // machinery then SKIPS its 60 fps slot (a strih FIFO hold -> the cam1 align sawtooth).
            // A delta after the call means this iteration dropped one; we register a bounded make-up
            // so the gate reclaims exactly that slot with the nearest good frame on its next shed.
            let corrupted_before = capture.corrupted_frames();
            // #1242 — the previous emitted iteration's send-stagger sleep ran just before THIS
            // dequeue and shortened it by exactly that much. Taken (reset to 0) here, before the
            // dequeue, so it always pairs with the very next dequeue — even when that buffer is a
            // corrupted one that never reaches the callback below.
            let stagger_slept_ms = std::mem::take(&mut last_stagger_sleep_ms);
            // ZERO-COPY: Process frame directly from mmap buffer without copying
            let result = capture.process_frame(|data, info| {
                // #1242 — this callback's start (per-frame work = callback time minus the stagger
                // sleep) and whether the frame came from an already non-empty queue (the loop is
                // behind → skip the stagger sleep for it).
                let cb_started = std::time::Instant::now();
                let mut frame_backlogged = false;
                // #286 / issue 1372 — EVERY captured frame (regardless of the emit/decimate
                // decisions below) takes ONE bracketed clock read: the monotonic->realtime offset is
                // re-sampled at the 100-frame cadence and, when the wall moved 2 ms or more against
                // it (a DanteSync date step), in THIS frame, so this frame's tracked slot and stamp
                // are already in the new epoch (ROZHODNUTÉ 6033853074). A preempted read decides
                // nothing.
                let (mono_before, wall, mono_after) = read_mono_wall_mono_ns();
                if let camera_box::genlock_stamp::OffsetResample::WallStep { step_ns } =
                    stamp_offset.observe_frame(mono_before, wall, mono_after)
                {
                    tracing::info!(
                        "#1372 stamp offset re-sampled on a wall step of {:+.3} ms",
                        step_ns as f64 / 1e6
                    );
                }
                let mono_to_real_offset_100ns = stamp_offset.offset_100ns();
                // Issue 1367 D2 — track every good frame; `Some` = the tracker drives this frame's
                // stamp and gate decision, `None` = today's raw stamp and poll-time gate.
                picture_gaps.note(
                    info.sequence,
                    (info.capture_monotonic_100ns.max(0) as u64) * 100,
                );
                let phase_slot_ns = capture_phase.stamp_frame(
                    info.sequence,
                    (info.capture_monotonic_100ns.max(0) as u64) * 100,
                    mono_to_real_offset_100ns.saturating_mul(100),
                    out_interval_ns,
                );
                // Issue 1371 — one line per re-seed / hidden drop, with the residuals behind it.
                if let Some(note) = capture_phase.note() {
                    tracing::info!("{}", note.log_line());
                }

                // #299 — chroma sample: every CHROMA_SAMPLE_FRAMES captured frames
                // (regardless of emit/decimate decisions so we always sample the raw
                // device output). Stored in `last_chroma`; logged on the 5-second tick.
                chroma_frame_ctr = chroma_frame_ctr.wrapping_add(1);
                if chroma_frame_ctr.is_multiple_of(camera_box::capture::CHROMA_SAMPLE_FRAMES) {
                    last_chroma = Some(camera_box::capture::mean_chroma(
                        data,
                        info.width as usize,
                        info.height as usize,
                        info.stride as usize,
                    ));
                    // #1079 — sample the spatial-roughness term on the SAME frame, so
                    // `rough=` and `u_dev/v_dev` are always in lockstep on the log line.
                    last_roughness = Some(camera_box::capture::luma_roughness(
                        data,
                        info.width as usize,
                        info.height as usize,
                        info.stride as usize,
                    ));
                    // Issue 1430 -- the raw luma levels on the SAME frame.
                    last_luma = camera_box::luma_levels::luma_levels(
                        data,
                        info.width as usize,
                        info.height as usize,
                        info.stride as usize,
                    );
                }

                // #707 — did THIS frame's blocking V4L2 dequeue itself stall? Checked on EVERY
                // captured frame (regardless of emit/decimate decisions below), mirroring the
                // offset-sample/chroma-sample blocks above. See `capture_stall`'s module doc: this
                // is the missing capture-side half of the `send_stall` observability pair — a
                // WARN here on the NEXT natural CAM1-class recurrence, at the same time as an
                // `all_cambox_delivery_latency` spike, confirms the V4L2/USB/driver layer as the
                // mechanism; silence here (as already confirmed for `send_stall` on a real 2026-
                // 07-14 recurrence) would point elsewhere (e.g. strih's own presentation cadence,
                // per #726).
                if configured_capture_fps > 0.0 {
                    let capture_frame_interval_ms = 1000.0 / configured_capture_fps;
                    if camera_box::capture_stall::is_capture_stall(
                        info.dequeue_duration_ms,
                        capture_frame_interval_ms,
                    ) {
                        tracing::warn!(
                            "{}",
                            camera_box::capture_stall::capture_stall_warning(
                                info.dequeue_duration_ms,
                                capture_frame_interval_ms,
                                configured_capture_fps,
                            )
                        );
                    }
                }

                // vstack#114 -- what the gate below finds out about the picture, for the frame tap.
                let mut content = camera_box::frame_tap_feed::Content::default();
                if out_interval_ns > 0 {
                    // (#889) dupe-preferring decimation: pacing still decides WHEN a captured
                    // frame must be shed (`genlock_pacing::genlock_emit_gate`, unchanged); the content hash
                    // now decides WHICH captured frame is the victim — prefer shedding a
                    // grabber-repeat dupe over the unique tick captured right next to it. See
                    // `dupe_decimation`'s module doc for the full root-cause -> fix writeup.
                    let prev_boundary_ns = decimation_gate.next_boundary_ns();
                    // (#1145 round 3) one pass yields BOTH the exact content_hash (byte-identical
                    // buffer-repeat dupes, e.g. CAM1) AND a luma lattice for the noise-tolerant
                    // compare a marginal jittery over-rate card needs — its surplus is a noisy
                    // optical RE-SAMPLE of the same painted frame (sensor noise), which the exact
                    // hash misses, so it would be emitted as a "unique" (a held painted-id) forcing
                    // a compensating shed (a skipped painted-id) = the Δ1/Δ3 cadence churn.
                    let (content_hash, content_luma) = camera_box::dupe_decimation::dupe_content_sig(
                        data,
                        info.width as usize,
                        info.height as usize,
                        info.stride as usize,
                    );
                    // #1200 — count the capture-side byte-identical dupe fraction for the
                    // latch-halving detector (reusing the SAME content_hash just computed; this
                    // does NOT change any decimation decision below). A window at ~0.75 dupe
                    // fraction = each unique frame captured ~4x (15 unique/s in a 60fps stream);
                    // healthy 30fps-into-60fps is ~0.5. Accumulated per 5s report window, drained +
                    // reset there. prev_capture_hash persists across windows on purpose.
                    content.hash = content_hash;
                    content.repeat = prev_capture_hash == Some(content_hash);
                    if content.repeat {
                        window_dupe_captures = window_dupe_captures.saturating_add(1);
                    }
                    prev_capture_hash = Some(content_hash);
                    window_total_captures = window_total_captures.saturating_add(1);
                    // #1131 — did THIS frame come from a NON-EMPTY V4L2 queue (the driver already
                    // had it buffered, i.e. its blocking dequeue returned in well under one capture
                    // interval)? A buffered frame PROVES a real captured frame exists to fill the
                    // next un-emitted boundary, so the gate catches up one interval instead of
                    // grid-resyncing past it (the #1131 multi-slot-skip judder on a sick/wobbly
                    // grabber, whose 0-capture-dropped signature confirms the frames exist). A
                    // frame from an empty queue (the loop genuinely waited — a device/clock gap)
                    // keeps the pre-existing #131 forward-resync. Same `dequeue_duration_ms` signal
                    // the #707 capture-stall WARN reads, thresholded the other way.
                    // #1242 — add back the previous stagger sleep (taken before the dequeue) so a
                    // healthy empty-queue frame on a later camera never reads as "already buffered".
                    let queue_had_frame = if configured_capture_fps > 0.0 {
                        camera_box::capture_stall::frame_from_nonempty_queue(
                            camera_box::send_stagger::idle_wait_ms(
                                info.dequeue_duration_ms,
                                stagger_slept_ms,
                            ),
                            1000.0 / configured_capture_fps,
                        )
                    } else {
                        false
                    };
                    frame_backlogged = queue_had_frame;
                    // #1145 v2 — the MONOTONIC clocks the queue-depth drain needs: `now_mono` is
                    // read once here, `capture_mono` is the V4L2 buffer's own CLOCK_MONOTONIC
                    // capture instant (`FrameInfo::capture_monotonic_100ns`, 100ns units; 0 = no
                    // real measurement -> the drain self-disables for this frame). Their difference
                    // is this frame's queue residence, and consecutive capture instants feed the
                    // capture-takt EMA (both monotonic, immune to the DanteSync realtime steps
                    // `wall_clock_ns()` grids the emit boundary to).
                    let now_mono_ns = monotonic_clock_ns();
                    let capture_mono_ns = (info.capture_monotonic_100ns.max(0) as u64) * 100;
                    // (#1145 round 3) stage this frame's luma lattice for poll's noise-tolerant dupe
                    // compare (armed only under sustained over-rate, never two consecutive frames).
                    // Called immediately before poll, mirroring the hash for this same frame.
                    decimation_gate.note_frame_luma(content_luma);
                    // Issue 1367 D2 — the gate decides on the stamp slot, not the poll wall clock.
                    if let Some(slot_ns) = phase_slot_ns {
                        decimation_gate.note_stamp_slot(slot_ns);
                    }
                    let emit = decimation_gate.poll(
                        wall_clock_ns(),
                        out_interval_ns,
                        content_hash,
                        queue_had_frame,
                        now_mono_ns,
                        capture_mono_ns,
                    );
                    let next_boundary_ns = decimation_gate.next_boundary_ns();
                    // #707 — a clock discontinuity (DanteSync NTP/PTP step, or a stalled poll)
                    // can leap the gate's boundary past one or more intervals that are then
                    // NEVER emitted — the missing direct evidence for whether a clock step is
                    // what's behind a #666/#707-class transient emit-rate deficit. See
                    // `genlock_pacing::boundary_skip_count`'s own doc comment.
                    // (#1145 v2.1) DEDUCT the fast-drain's INTENTIONAL extra boundary advance: a
                    // FastDrain retires an already-stale boundary (advances +2), which
                    // `boundary_skip_count` would otherwise report as ONE un-emitted-content SKIP —
                    // the sick-leg / clock-step signature `leg-health-guard.sh` hard-fails on. An
                    // intentional drain is NOT that, so it must contribute 0 to the #707 diagnostic.
                    let skipped = camera_box::genlock_pacing::boundary_skip_count(
                        prev_boundary_ns,
                        next_boundary_ns,
                        out_interval_ns,
                    )
                    .saturating_sub(decimation_gate.last_poll_intentional_extra_advance());
                    if skipped > 0 {
                        // #752 — do NOT log per skip (that was the ~10/s storm). Accumulate; the
                        // 5s Streaming report below drains ONE aggregated WARN with the count.
                        emit_skip_log.record(skipped);
                    }
                    if !emit {
                        return; // decimated -- either blind pacing or a preferred dupe shed
                    }
                }
                // #1242 — the send-stagger anchor: the instant this frame passed the emit gate.
                // The per-camera offset below is measured from HERE, so the small per-frame work
                // between the gate and the send never adds to (or drifts) the stagger.
                let stagger_anchor = std::time::Instant::now();
                // #275b — ONE cam1 emit-instant wall-clock stamp (CLOCK_REALTIME, the DanteSync
                // clock), shared by the burned QR's gen_ts AND the grab-recording tee, so both
                // describe the SAME instant even when the async submit below back-pressures (the
                // grab ts must not drift later than the emit, which would inflate cam2→cam1 latency).
                let emit_wall_ns = wall_clock_ns() as i64;

                // #286 — this frame's real CAPTURE instant, mapped from the V4L2-stamped
                // CLOCK_MONOTONIC domain into CLOCK_REALTIME. THIS (not `emit_wall_ns`) is
                // the basis for the emitted NDI genlock timecode below, so a grabber card's
                // photon->dequeue latency can no longer leak into the stamp. `emit_wall_ns`
                // is retained unchanged for the burn's own `gen_ts_ns` + grab-record tee
                // (see genlock_stamp's module doc — those stay arrival-based on purpose).
                // Issue 1367 D2 — while driven, the middle of the tracked slot the gate decided on.
                let capture_realtime_100ns = camera_box::capture_phase::stamp_instant_100ns(
                    phase_slot_ns,
                    out_interval_ns,
                    info.capture_monotonic_100ns,
                    mono_to_real_offset_100ns,
                );

                // #105 node 2 — tee the EMITTED (original, unburned) frame to the cam1 grab
                // recording at the emit instant. A broken grab stream stops recording but NEVER
                // the NDI send (the measured pipeline must not be disturbed by a recorder fault).
                // One closure so the burn path and the production path can't drift.
                let mut tee_grab = |data: &[u8]| {
                    if let Some(rec) = grab_recorder.as_mut() {
                        if let Err(e) = rec.write_frame(data, emit_wall_ns) {
                            tracing::error!("grab-record write failed, stopping recorder: {}", e);
                            grab_recorder = None;
                        }
                    }
                };

                // #275b ASYNC BURN PATH (test mode: probe + CAMERA_BOX_BURN_RUN_ID). Stamp the
                // emitted frame's burn id + emit-instant gen_ts + gate-instant NDI timecode HERE
                // (the genlock-authoritative moment), copy the frame, and hand it to the burn
                // thread. The heavy QR render + NDI send run OFF this thread so the burn no longer
                // caps the emit rate; the bounded ring back-pressures (never drops) → the burn id
                // ↔ emitted-frame mapping stays strictly 1:1. When the burn is OFF (production /
                // non-burn), control falls through to the verbatim zero-copy send below.
                // (#1167 v4) ONE send path (burn or production) for BOTH the current frame and the
                // empty-queue starvation repeats below, parameterized by the genlock emit timecode.
                // Factored so a repeat and the current frame can never drift in how they send. Every
                // capture of `emit_one` is disjoint from the per-poll `decimation_gate` borrow above.
                // Issue 1387 slice 1a — the CURRENT frame's JPEG XS stamp for its burn job: set
                // right before the current frame's `emit_one` below, taken by the job it builds, so
                // a starvation repeat (emitted first) carries none.
                #[cfg(feature = "probe")]
                let burn_jxs_current: std::cell::Cell<
                    Option<camera_box::probe::burn_jxs::BurnJxsOffer>,
                > = std::cell::Cell::new(None);
                // vstack#97 item 5 — the NDI timecodes of this iteration, handed over in one job.
                let mut ndi_timecodes: Vec<i64> = Vec::new();
                let mut emit_one = |emit_timecode_100ns: i64| {
                    // #275b ASYNC BURN PATH (test mode: probe + CAMERA_BOX_BURN_RUN_ID).
                    #[cfg(feature = "probe")]
                    if let (Some(ring), Some(run_id)) = (burn_ring.as_ref(), burn_run_id) {
                        // #279 FIX 3 — the NDI sender lives on the burn thread, so EVERY emitted frame
                        // must route through the ring. The QR is rendered ONLY for YUYV (the burner
                        // assumes that layout); a v4l2 format substitution yields a non-YUYV frame that
                        // is sent UNBURNED (passthrough) — never dropped, so a substitution can't kill
                        // the cam1 feed (restores the pre-#275b `_ => data` graceful degradation).
                        let fourcc = info.fourcc.str().unwrap_or("");
                        let render_qr = camera_box::probe::genlock::burn_should_render_qr(fourcc);
                        if !render_qr {
                            tracing::warn!(
                                "#275b burn active but frame fourcc is {} (not YUYV) — emitting UNBURNED passthrough (cam1 should always be YUYV)",
                                if fourcc.is_empty() { "?" } else { fourcc }
                            );
                        }
                        let frame_id = burn_ids.next_id();
                        // #280 — copy the mmap frame into a RECYCLED pool buffer (reused, or allocated
                        // only when the free list is empty) instead of a fresh per-frame `to_vec`. The
                        // mmap is valid only inside this callback, so a copy is still required to cross
                        // the thread boundary — but a reused buffer keeps its ~4MB capacity so the
                        // copy does not reallocate. clear()+extend reuses that capacity in place.
                        let mut buf = burn_pool.take();
                        buf.clear();
                        buf.extend_from_slice(data);
                        let job = BurnJob {
                            buf,
                            info,
                            run_id,
                            frame_id,
                            // #286 BUG SITE #1 FIX — the emitted frame's genlock NDI timecode keys on
                            // the real CAPTURE instant (`capture_realtime_100ns`), not an arrival-based
                            // boundary. `gen_ts_ns` stays arrival (`emit_wall_ns`) unchanged — it feeds
                            // the #624/#625 latency measurement. (#1167 v4) `emit_timecode_100ns` is
                            // the per-frame boundary timecode (the current frame, or a repeat's own
                            // earlier boundary), so every send lands in its own downstream FIFO slot.
                            gen_ts_ns: emit_wall_ns,
                            emit_timecode_100ns,
                            render_qr,
                            jxs: burn_jxs_current.take(),
                        };
                        // BLOCKING submit (back-pressures, never drops → 1:1 preserved). Count the
                        // emit ONLY on success: any Err means the frame was NOT sent, so it must not
                        // inflate the emitted-fps stat. #279 FIX 2 — a full-ring submit is
                        // interruptible on shutdown (ShutdownInterrupted), distinct from the burn
                        // thread being gone (Closed).
                        // On either Err the un-sent job (and its #280 pooled buffer) is dropped/freed
                        // — both are TERMINAL paths (shutdown signalled, or the burn thread is gone),
                        // never steady state, so not returning the buffer to the pool cannot leak.
                        match ring.submit(job) {
                            // #944 — a queued burn job is the strongest emit-liveness signal available
                            // on this thread (the burn thread performs the actual NDI send asynchronously).
                            Ok(()) => {
                                emit_count += 1;
                                frame_dispatched = true;
                            }
                            Err(SubmitError::ShutdownInterrupted(_)) => tracing::info!(
                                "#275b cam1-burn submit interrupted by shutdown — frame_id={} not sent",
                                frame_id
                            ),
                            Err(SubmitError::Closed(_)) => tracing::error!(
                                "#275b cam1-burn ring closed — burn thread gone (frame_id={} run_id={} not sent)",
                                frame_id, run_id
                            ),
                        }
                        tee_grab(data);
                        return; // handed to the burn thread; the sender lives there now
                    }

                    // PRODUCTION / non-burn path (vstack#97 item 5): the frame's timecodes are
                    // gathered here (the starvation repeats, then the frame's own) and the frame is
                    // handed to the `ndi-send` thread ONCE, after the current frame's `emit_one`
                    // below. #944 — a hand-off counts as dispatched (it never fails, never waits).
                    ndi_timecodes.push(emit_timecode_100ns);
                    frame_dispatched = true;
                    emit_count += 1; // reached only when the frame passed the gate
                    tee_grab(data);
                };

                // The current frame's CAPTURE-based genlock timecode (the base boundary).
                let capture_timecode_100ns = camera_box::genlock_stamp::genlock_emit_timecode_100ns(
                    capture_realtime_100ns,
                    // `emit_wall_ns` is nanoseconds; this parameter is 100ns units.
                    emit_wall_ns / 100,
                    send_fps as i64,
                );
                // Issue 1367 D2 — the last emitted stamp, on both paths (no false gap on a switch).
                if out_interval_ns > 0 {
                    decimation_gate
                        .note_emitted_stamp_100ns(capture_timecode_100ns, out_interval_ns);
                }
                // Issue 1387 slice 1b -- the JPEG XS link takes the current frame HERE, once its
                // genlock timecode is fixed and BEFORE the stagger sleep and the NDI send, so it
                // never waits for the NDI send call. Only the frames on the strih 30 fps grid go
                // (the even slots of the per-second emit grid, chosen by this timecode; owner
                // decision 29.10.2026); NDI keeps every frame. The capture thread converts the frame straight
                // into a free planar picture (AVX2, no separate copy) or counts a drop while both
                // pictures are in flight; it never blocks. Its cost lands inside the #1242 stagger
                // offset (the sleep below shrinks by it) and the work the 5 s line reports. The
                // timecode is the very one the NDI frame below carries.
                if let Some(jxs) = jxs_sender.as_ref() {
                    jxs.offer(&camera_box::jxs_send::JxsFrame {
                        data,
                        width: info.width,
                        height: info.height,
                        stride: info.stride,
                        yuyv: info.fourcc.str().map(|f| f == "YUYV").unwrap_or(false),
                        timecode_100ns: capture_timecode_100ns,
                        emit_fps: send_fps,
                        // the RAW capture instant (never the tracker's slot middle the timecode
                        // is floored from while locked), for the handoff diagnostics' split
                        capture_realtime_100ns: camera_box::genlock_stamp::capture_realtime_100ns(
                            info.capture_monotonic_100ns,
                            mono_to_real_offset_100ns,
                        ),
                    });
                }
                // Issue 1501 -- the cameraman's local preview: while the power-button switch says
                // local, every second emitted frame is copied into the display's tap (one row
                // memcpy under try_lock, a busy slot is a counted skip, never a wait); otherwise
                // one atomic load. Its cost, like the JPEG XS offer above, lands inside the
                // stagger offset below.
                preview_tap_capture.offer(
                    data,
                    info.width,
                    info.height,
                    info.stride,
                    u32::from_le_bytes(info.fourcc.repr),
                );
                // vstack#114 -- and the frame tap for another process: the emitted frames JPEG XS
                // does not take, a copy of the luma with a reader attached, else one atomic load.
                // Its cost lands inside the stagger offset below too.
                frame_tap.offer(data, &info, capture_timecode_100ns, send_fps, content);
                // #1242 — the per-camera NDI send stagger, ONCE per emitted iteration: after the
                // genlock timecode above is fixed (it never moves) and before the first send (the
                // starvation repeats and the current frame leave back-to-back behind one delay).
                // The emit grid is untouched — the gate already polled the wall clock above and
                // never reads the send instant. Covers the production zero-copy send AND the burn
                // ring hand-off, so the send timing matches production in an E2E run. The measured
                // sleep feeds the next frame's #1131 buffered-queue signal (`idle_wait_ms`). A frame
                // that already came from a non-empty queue skips the sleep: the capture loop is
                // behind, and captured frames beat the network optimisation (counted per 5 s).
                let mut stagger_slept_now_ms = 0.0;
                if camera_box::send_stagger::should_sleep(send_stagger_offset, frame_backlogged) {
                    let remaining = camera_box::send_stagger::remaining_sleep(
                        send_stagger_offset,
                        stagger_anchor.elapsed(),
                    );
                    if !remaining.is_zero() {
                        let slept_from = std::time::Instant::now();
                        std::thread::sleep(remaining);
                        stagger_slept_now_ms = slept_from.elapsed().as_secs_f64() * 1000.0;
                        stagger_window.note_slept(
                            remaining.as_secs_f64() * 1000.0,
                            stagger_slept_now_ms,
                        );
                    } else {
                        // The work before the send already ate the whole offset — no sleep needed.
                        stagger_window.note_past_offset();
                    }
                } else if !send_stagger_offset.is_zero() {
                    stagger_window.note_skipped();
                }
                last_stagger_sleep_ms = stagger_slept_now_ms;
                // (#1167 v4) An UNDER-rate dip left `starvation_repeats` empty-queue 60fps boundaries
                // unfilled (poll reported them, capped + gated on a measured sustained under-rate). Fill
                // each by re-emitting the CURRENT good frame (it passed process_frame's corruption
                // check — never corrupted content), EARLIEST slot first with its own boundary timecode,
                // THEN emit the current frame. `0` in every healthy / over-rate window, so the loop is a
                // no-op and the emit is byte-identical to the pre-v4 single send there.
                let starvation_repeats = decimation_gate.last_poll_starvation_repeats();
                for j in (1..=starvation_repeats).rev() {
                    emit_one(camera_box::genlock_pacing::starvation_repeat_timecode_100ns(
                        capture_timecode_100ns,
                        j,
                        send_fps as i64,
                    ));
                }
                // Issue 1387 slice 1a — burn mode: the JPEG XS link lives on the burn thread, so
                // the CURRENT frame's job carries the stamp the production offer above passes (the
                // repeats went out without one, NDI-only).
                #[cfg(feature = "probe")]
                if burn_ring.is_some() {
                    burn_jxs_current.set(Some(camera_box::probe::burn_jxs::BurnJxsOffer {
                        timecode_100ns: capture_timecode_100ns,
                        emit_fps: send_fps,
                        capture_realtime_100ns: camera_box::genlock_stamp::capture_realtime_100ns(
                            info.capture_monotonic_100ns,
                            mono_to_real_offset_100ns,
                        ),
                    }));
                }
                emit_one(capture_timecode_100ns);
                // vstack#97 item 5 — one hand-off for the repeats and the current frame: a copy into
                // a pooled buffer, then back to the dequeue; the `ndi-send` thread sends them.
                if let Some(h) = ndi_handoff.as_ref() {
                    if !ndi_timecodes.is_empty() {
                        h.offer(data, info, std::mem::take(&mut ndi_timecodes));
                    }
                }
                // #1242 — this emitted iteration's work (everything in the callback except the
                // stagger sleep): the capture-loop margin the 5 s summary reports per box.
                if !send_stagger_offset.is_zero() {
                    stagger_window.note_work(
                        cb_started.elapsed().as_secs_f64() * 1000.0 - stagger_slept_now_ms,
                    );
                }
            });

            // #945 — heartbeat: `capture.process_frame(...)` above just RETURNED (Ok or Err,
            // checked below) — proof the blocking V4L2 dequeue is not wedged. Updated
            // unconditionally on EITHER outcome, and unconditional on whether a frame was
            // actually emitted/interesting inside the closure above, so a genuine no-signal
            // condition (the device still delivering blank frames or a fast repeating error)
            // never itself starves the heartbeat — see `capture_wedge`'s module doc.
            wedge_heartbeat_ns.store(
                wedge_watchdog_epoch.elapsed().as_nanos() as u64,
                Ordering::Relaxed,
            );

            // #1167 — a corrupted buffer was dropped this iteration (before the emit gate, see the
            // snapshot above). Only meaningful while genlock decimation is active (out_interval_ns
            // > 0 — the gate is polled); register one make-up so the gate fills the slot the dropped
            // frame vacated with the nearest good frame instead of letting the over-rate absorption
            // skip it. Bounded inside the gate, so this never over-emits.
            if out_interval_ns > 0 && capture.corrupted_frames() > corrupted_before {
                decimation_gate.note_corrupted_frame();
            }
            // vstack#104 — a corrupted buffer before any good emit arms the #944 emit-freeze
            // watchdog, so a stream corrupted from its first buffer (a re-plugged card) restarts
            // and re-opens the device instead of staying black.
            if capture.corrupted_frames() > corrupted_before {
                let now_ns = wedge_watchdog_epoch.elapsed().as_nanos() as u64;
                emit_liveness_capture.note_corrupted(now_ns);
                // vstack#134 — after a boot that can be the card's first open: open it again.
                if let Some(n) = first_open.again(&emit_liveness_capture, now_ns) {
                    tracing::warn!(
                        "the capture card gave only corrupted buffers since it was opened: opening \
                         it again, try {n} (vstack#134)"
                    );
                    power.reopen();
                }
            }

            match result {
                Ok(()) => {
                    frame_count += 1;

                    // #707 B1 — feed the per-second emit/capture ring (MONOTONIC clock) so a
                    // sub-5s emit pause surfaces instead of averaging into the 5s report. WARN the
                    // instant any completed 1-second bucket's emit dips below the send floor: this
                    // is the box-side prong of #707 B1's freeze discriminator — if it fires during
                    // a strih freeze the box emit path dipped; if the box stays clean (buckets ~60)
                    // while strih freezes, the loss is downstream (link / NDI SDK), read off the
                    // transport sampler instead.
                    let emitted_this = (emit_count - emit_before) as u32;
                    // #944 — stamp the emit-liveness heartbeat when a good frame was DISPATCHED to
                    // NDI this iteration (`frame_dispatched`: handed to the `ndi-send` thread, or a
                    // queued burn job). A corrupted buffer returns Ok without dispatching, so this
                    // never advances on a frozen-output stream — exactly the signal #945's
                    // return-based heartbeat cannot see. Shared #945 watchdog epoch so the poll can
                    // subtract it.
                    if frame_dispatched {
                        first_open.forget();
                        emit_liveness_capture
                            .note_emit(wedge_watchdog_epoch.elapsed().as_nanos() as u64);
                    }
                    let now_mono_ns = ring_epoch.elapsed().as_nanos() as u64;
                    for bucket in emit_ring.observe(now_mono_ns, emitted_this, 1) {
                        if camera_box::emit_rate_ring::emit_bucket_below_floor(
                            bucket.emit,
                            send_fps as f64,
                            camera_box::emit_rate_ring::BUCKET_FLOOR_FRACTION,
                        ) {
                            tracing::warn!(
                                "#707 B1 emit-1s DIP: a 1-second window emitted {} frames vs a {} fps configured send rate (floor {:.0}) while capture stayed {} that second — a sub-5s emit pause on THIS box. Discriminator: during a strih freeze this WARN = the box emit path dipped; if the box stays clean while strih freezes, the loss is downstream (link/NDI SDK — read the transport sampler CSV). recent emit-1s: {:?} cap-1s: {:?}",
                                bucket.emit,
                                send_fps,
                                send_fps as f64 * camera_box::emit_rate_ring::BUCKET_FLOOR_FRACTION,
                                bucket.capture,
                                emit_ring.emit_buckets(),
                                emit_ring.capture_buckets(),
                            );
                        }
                    }

                    // Report fps every 5 seconds. Under genlock decimation the
                    // emit rate (frames actually sent) differs from the capture
                    // rate — log both so a decimation regression (e.g. emitting
                    // 0 or 60 instead of 30) is visible on-device.
                    let elapsed = last_report.elapsed();
                    if elapsed.as_secs() >= 5 {
                        let secs = elapsed.as_secs_f64();
                        let cap_fps = frame_count as f64 / secs;
                        let dropped = capture.dropped_captures();
                        // #696 — a cumulative count of buffers DELIVERED on schedule but
                        // dropped for content corruption (V4L2_BUF_FLAG_ERROR / a short
                        // buffer) — distinct from `dropped` (frames the device never
                        // delivered at all). Surfaced alongside capture-dropped so this
                        // failure class (previously invisible to any rate/sequence-based
                        // check) shows up in the routine 5s report.
                        let corrupted = capture.corrupted_frames();
                        // #1193 — the dupe-victim shed count this window, hoisted here so the
                        // over-rate self-heal trigger below (outside the `out_interval_ns > 0`
                        // block) can read it. It is drained from `take_shed_counts()` exactly once
                        // (inside that block); a non-genlock box (out_interval_ns == 0) never drains
                        // it, so it stays 0 → the over-rate trigger's churn band never confirms,
                        // which is correct (no decimation gate → no dupe-victim sheds).
                        let mut window_dupe_shed: u64 = 0;
                        // Issue 1540 -- this window's output repeats + blind sheds for the
                        // cumulative video counters (0 without the decimation gate).
                        let mut window_repeats: u64 = 0;
                        let mut window_blind_shed: u64 = 0;
                        if out_interval_ns > 0 {
                            let emit_fps = emit_count as f64 / secs;
                            tracing::info!(
                                "Streaming: {:.1} fps emitted / {:.1} fps captured ({} sent, {} captured, {} capture-dropped, {} corrupted)",
                                emit_fps,
                                cap_fps,
                                emit_count,
                                frame_count,
                                dropped,
                                corrupted
                            );

                            // (#889) periodic mechanism-visibility log — proves on a live box
                            // that dupe-preferring decimation is actually shedding grabber
                            // dupes (vs the pre-existing blind pacing drop), on the SAME 5s
                            // cadence as the #752 emit-gate-skip summary below. Printed every
                            // window (never suppressed on 0/0 — a healthy card legitimately
                            // shows 0/0, which is the self-neutralizing behavior by design, not
                            // the mechanism being off).
                            let (
                                dupe_shed,
                                blind_shed,
                                dupe_emitted,
                                retired,
                                drained,
                                fast_drained,
                            ) = decimation_gate.take_shed_counts();
                            // #1193 — capture the dupe-victim shed count for the over-rate trigger
                            // below (this is the ONLY drain of this counter per window).
                            window_dupe_shed = dupe_shed;
                            // (#1167 v4) the starvation last-frame-repeat count is drained SEPARATELY
                            // (the 6-tuple above is byte-frozen) and appended to the summary segment.
                            let starvation_repeats = decimation_gate.take_starvation_repeats();
                            window_repeats = starvation_repeats;
                            window_blind_shed = blind_shed;
                            tracing::info!(
                                "{}",
                                camera_box::dupe_decimation::dupe_shed_summary(
                                    dupe_shed,
                                    blind_shed,
                                    dupe_emitted,
                                    retired,
                                    drained,
                                    fast_drained,
                                    starvation_repeats,
                                    5
                                )
                            );
                            // #1242 — the send-stagger window: slept / skipped (backlogged) frames and
                            // the worst per-frame work vs the capture interval. WARN when a frame
                            // skipped its stagger or no margin was left; a box with offset 0 (CAM1,
                            // unknown hostname) prints nothing.
                            if !send_stagger_offset.is_zero() {
                                let stagger_summary = camera_box::send_stagger::window_summary(
                                    &stagger_window.take(),
                                    send_stagger_offset.as_micros() as u64,
                                    if configured_capture_fps > 0.0 {
                                        1000.0 / configured_capture_fps
                                    } else {
                                        0.0
                                    },
                                );
                                if stagger_summary.1 {
                                    tracing::warn!("{}", stagger_summary.0);
                                } else {
                                    tracing::info!("{}", stagger_summary.0);
                                }
                            }

                            // #666 — emit-vs-capture health: WARN when the EMITTED fps has
                            // sustained a deviation from the box's configured genlock SEND rate
                            // (not the negotiated CAPTURE rate — capture can stay perfectly
                            // healthy while the emit/genlock-gate path alone degrades) for
                            // CAPTURE_RATE_WARN_WINDOWS consecutive report windows. Live finding
                            // (cam5/cam6, 2026-07-11): a transient ~20% emit deficit (captured
                            // rate unaffected, 0 capture-dropped) that self-recovered within
                            // ~5 minutes with no restart — this WARN is the automatic signal a
                            // future recurrence needs instead of relying on someone noticing live.
                            let emit_deviant = camera_box::capture_rate_health::is_rate_deviant(
                                emit_fps,
                                send_fps as f64,
                                camera_box::capture_rate_health::EMIT_RATE_TOLERANCE_PCT,
                            );
                            consecutive_emit_breaches =
                                camera_box::capture_rate_health::next_consecutive_breaches(
                                    consecutive_emit_breaches,
                                    emit_deviant,
                                );
                            if camera_box::capture_rate_health::should_warn(
                                consecutive_emit_breaches,
                                camera_box::capture_rate_health::CAPTURE_RATE_WARN_WINDOWS,
                            ) {
                                tracing::warn!(
                                    "#666 emit-delivery-rate DEFECTIVE: {:.2} fps emitted vs {:.2} fps configured send rate (captured stayed {:.2} fps, {} capture-dropped) — >{:.1}% deviation sustained for {} consecutive report windows, ~{}s (network/genlock-gate hiccup, not a capture-device defect — see #666)",
                                    emit_fps,
                                    send_fps as f64,
                                    cap_fps,
                                    dropped,
                                    camera_box::capture_rate_health::EMIT_RATE_TOLERANCE_PCT,
                                    consecutive_emit_breaches,
                                    consecutive_emit_breaches as u64 * 5
                                );
                            }
                        } else {
                            tracing::info!(
                                "Streaming: {:.1} fps ({} frames, {} capture-dropped, {} corrupted)",
                                cap_fps,
                                frame_count,
                                dropped,
                                corrupted
                            );
                        }
                        // vstack#97 item 5 -- what the `ndi-send` thread sent in this window, and
                        // the frames a newer one replaced while they waited for its send (NDI-only:
                        // the capture and JPEG XS lost none of them).
                        let ndi_window = ndi_handoff.as_ref().map(|h| h.take_window());
                        if let Some(w) = ndi_window.filter(|w| w.dropped > 0) {
                            tracing::warn!(
                                "vstack#97 NDI send: {} frame(s) not sent in the last 5 s because the send had not finished the previous frame (a late NDI receiver); {} sent; NDI only, the capture and JPEG XS lost none",
                                w.dropped,
                                w.sent
                            );
                        }
                        // A send that never returns is a wedged NDI SDK: restart, as the #945
                        // capture wedge did while this send ran on the capture thread.
                        if let Some(busy) = ndi_handoff
                            .as_ref()
                            .and_then(|h| h.busy_for(std::time::Instant::now()))
                            .filter(|b| camera_box::ndi_send_thread::is_wedged(Some(*b)))
                        {
                            if pending_self_heal_exit_code.is_none() {
                                tracing::error!(
                                    "{}",
                                    camera_box::ndi_send_thread::wedge_message(busy)
                                );
                                running_capture.store(false, Ordering::Relaxed);
                                pending_self_heal_exit_code =
                                    Some(camera_box::ndi_send_thread::NDI_SEND_WEDGE_EXIT_CODE);
                            }
                        }
                        // vstack#173 -- the burn thread's output stays as it started.
                        let ndi_on = if ndi_handoff.is_some() {
                            ndi_config.ndi_output()
                        } else {
                            ndi_on_at_start
                        };
                        // Issue 1540 -- fold this finished window into the served totals.
                        video_counters.note_capture_window(
                            &camera_box::cambox_video_stats::CaptureWindow {
                                captured: frame_count,
                                sent: emit_count,
                                capture_dropped_total: dropped,
                                corrupted_total: corrupted,
                                starvation_repeats: window_repeats,
                                blind_shed: window_blind_shed,
                                ndi_sent: ndi_window.map(|w| w.sent),
                                ndi_dropped: ndi_window.map_or(0, |w| w.dropped),
                                ndi_off: ndi_windows.was_off(ndi_on),
                            },
                        );
                        // Issue 1592 -- and its input: the captured rate and the newest luma sample
                        // (a black input reads `p99=0`, the 12.12 cam1 / cam3 / cam4 windows).
                        // vstack#93 -- and what tells a slow source clock apart from lost
                        // pictures: the pictures missing in the timestamps and the source's rate.
                        video_counters.note_capture_clock(
                            picture_gaps.missing(),
                            capture_phase.source_rate_ppm(out_interval_ns),
                        );
                        video_counters.note_capture_input(
                            &camera_box::cambox_video_stats::InputWindow {
                                fps: cap_fps,
                                luma_p99: last_luma.map(|l| l.p99),
                                at_unix_ms: camera_box::cambox_video_stats::now_unix_ms(),
                            },
                        );
                        // vstack#114 -- the frame tap's window: its copies and their time.
                        let tap_window = frame_tap.take_window();
                        video_counters.note_frame_tap(&tap_window);
                        if let Some(line) = camera_box::frame_tap_feed::window_line(&tap_window) {
                            tracing::info!("{line}");
                        }
                        // #707 B1 — print the per-second emit/capture ring alongside the 5s
                        // average so a sub-5s emit pause (the #707 freeze) is visible in the log
                        // even when it averaged out of the fps line above. Buckets are oldest-first,
                        // one per completed 1-second window.
                        // Issue 1367 D2 — the tracker's tokens, appended after the buckets.
                        tracing::info!(
                            "#707 emit-1s: {:?} cap-1s: {:?} (1-second buckets, oldest first){}",
                            emit_ring.emit_buckets(),
                            emit_ring.capture_buckets(),
                            capture_phase.status_tokens(out_interval_ns),
                        );

                        // #944 — surface the age of the last EMITTED good frame on this same 5s
                        // cadence so a frozen output is visible in journald directly, without
                        // diffing successive `Streaming:` timestamps. Computed from the same u64
                        // heartbeat + shared #945 watchdog epoch the emit-freeze watchdog polls.
                        if let Some(last_emit_hb_ns) = emit_liveness_capture.last_emit_ns() {
                            let now_hb_ns = wedge_watchdog_epoch.elapsed().as_nanos() as u64;
                            let last_emit_age_s =
                                now_hb_ns.saturating_sub(last_emit_hb_ns) as f64 / 1_000_000_000.0;
                            tracing::info!(
                                "#944 last-emit-age: {:.1}s (emit-freeze watchdog restarts at {:.0}s of no emit while capture stays alive)",
                                last_emit_age_s,
                                camera_box::emit_freeze::EMIT_FREEZE_THRESHOLD_S,
                            );
                        } else {
                            tracing::info!("#944 last-emit-age: n/a (no frame emitted yet)");
                        }

                        // #752 — ONE aggregated emit-gate-skip WARN per report window (drains +
                        // resets the accumulator). A clean window logs nothing; a skipping window
                        // logs a single line with the event count + total boundaries skipped,
                        // instead of the ~10/s per-skip storm that starved the emit thread.
                        if let Some((skip_events, skip_total)) = emit_skip_log.take() {
                            tracing::warn!(
                                "{}",
                                camera_box::emit_skip_log::skip_summary_warning(
                                    skip_events,
                                    skip_total,
                                    5
                                )
                            );
                        }

                        // #656 — capture-delivery-rate health: WARN when the captured fps has
                        // sustained a >1% deviation from the device's negotiated capture rate
                        // for CAPTURE_RATE_WARN_WINDOWS consecutive report windows (a real
                        // capture-device rate defect, e.g. a USB dongle silently re-negotiating
                        // its rate) — never on a single momentary blip. This is the automatic
                        // regression signal that replaces after-the-fact tick-pattern
                        // archaeology on a recorded E2E run (the #656 root cause).
                        let rate_deviant = camera_box::capture_rate_health::is_rate_deviant(
                            cap_fps,
                            configured_capture_fps,
                            capture_rate_tolerance_pct,
                        );
                        consecutive_rate_breaches =
                            camera_box::capture_rate_health::next_consecutive_breaches(
                                consecutive_rate_breaches,
                                rate_deviant,
                            );
                        let jitter_confirmed = camera_box::capture_rate_health::should_warn(
                            consecutive_rate_breaches,
                            camera_box::capture_rate_health::CAPTURE_RATE_WARN_WINDOWS,
                        );

                        // #717 — SUSTAINED-band check: a SEPARATE, narrower tolerance
                        // (`sustained_rate_tolerance_pct`) + a longer required run
                        // (`SUSTAINED_WARN_WINDOWS`, 60s) so a genuinely chronic deviation (e.g.
                        // cam1's #674 chronic 63.9-64.0fps) still trips self-heal even while it
                        // stays comfortably inside the wide jitter floor above — #685's widening
                        // is still correct for genuinely short-lived quantization jitter (band
                        // (a)); this catches band (b), the sustained case #685 over-corrected
                        // away. See `capture_rate_health::sustained_tolerance_pct_for_model`'s doc.
                        let sustained_deviant = camera_box::capture_rate_health::is_rate_deviant(
                            cap_fps,
                            configured_capture_fps,
                            sustained_rate_tolerance_pct,
                        );
                        consecutive_sustained_breaches =
                            camera_box::capture_rate_health::next_consecutive_breaches(
                                consecutive_sustained_breaches,
                                sustained_deviant,
                            );
                        let sustained_confirmed = camera_box::capture_rate_health::should_warn(
                            consecutive_sustained_breaches,
                            camera_box::capture_rate_health::SUSTAINED_WARN_WINDOWS,
                        );

                        // #971 — CHRONIC-band check: the SAME streak (`consecutive_sustained_
                        // breaches`) as the 60s sustained-confirm above, just held to the much
                        // longer `CHRONIC_SUSTAINED_WARN_WINDOWS` (15 min) bar before it counts.
                        // See `capture_rate_selfheal::should_trigger_selfheal`'s doc for the full
                        // root-cause -> approach writeup.
                        let sustained_chronic = camera_box::capture_rate_health::should_warn(
                            consecutive_sustained_breaches,
                            camera_box::capture_rate_health::CHRONIC_SUSTAINED_WARN_WINDOWS,
                        );

                        // #909/#971 — the SUSTAINED band alone (a chronic-looking over-rate that
                        // stays inside the wide jitter envelope, e.g. cam1's 62-64fps) is EXPECTED
                        // grabber behavior for a SHORT while — the genlock decimation gate above
                        // absorbs any capture over-rate into exact NDI output BY DESIGN. Log it
                        // informational-only while it's merely sustained, not yet chronic (guarded
                        // `!sustained_chronic` so this line never claims "no USB reset triggered"
                        // in the same window one actually does — see the #971 CHRONIC block
                        // below). Only when the JITTER band ALSO confirms (genuinely beyond
                        // #685's widened per-model tolerance), OR the sustained deviation has
                        // become genuinely CHRONIC, does self-heal actually act.
                        if sustained_confirmed && !jitter_confirmed && !sustained_chronic {
                            tracing::info!(
                                "#717 capture-delivery-rate SUSTAINED band confirmed (informational at THIS tier — a USB reset AUTO-ESCALATES once this sustained deviation becomes chronic, see #971): {:.2} fps captured vs {:.2} fps configured/negotiated (>{:.1}% deviation sustained for {} consecutive report windows, ~{}s) — inside {}'s wide {:.1}% jitter-tolerant envelope; the genlock decimation gate absorbs this over-rate into exact NDI output by design, so NO USB reset is triggered yet (see #971: escalates to a reset if this persists to {}s)",
                                cap_fps,
                                configured_capture_fps,
                                sustained_rate_tolerance_pct,
                                consecutive_sustained_breaches,
                                consecutive_sustained_breaches as u64 * 5,
                                grabber_model,
                                capture_rate_tolerance_pct,
                                camera_box::capture_rate_health::CHRONIC_SUSTAINED_WARN_WINDOWS
                                    as u64
                                    * 5
                            );
                        }

                        if camera_box::capture_rate_selfheal::should_trigger_selfheal(
                            jitter_confirmed,
                            sustained_chronic,
                        ) {
                            if jitter_confirmed {
                                // #971 review finding: when BOTH bands confirm the same window,
                                // say so explicitly — otherwise the log reads as a plain jitter
                                // event and hides that the sustained band has ALSO gone chronic
                                // (harmless either way, since one reset covers both, but worth
                                // naming for anyone reading the journal later).
                                let chronic_note = if sustained_chronic {
                                    " (the sustained band is ALSO chronic this window, see #971 \
                                       — the same reset covers both)"
                                } else {
                                    ""
                                };
                                tracing::warn!(
                                    "#656 capture-delivery-rate DEFECTIVE: {:.2} fps captured vs {:.2} fps configured/negotiated (>{:.1}% deviation sustained for {} consecutive report windows, ~{}s, {} tolerance) — USB-reset the capture device (see #656, #685){}",
                                    cap_fps,
                                    configured_capture_fps,
                                    capture_rate_tolerance_pct,
                                    consecutive_rate_breaches,
                                    consecutive_rate_breaches as u64 * 5,
                                    grabber_model,
                                    chronic_note
                                );
                            } else {
                                tracing::warn!(
                                    "#971 capture-delivery-rate CHRONIC sustained-band DEFECTIVE: {:.2} fps captured vs {:.2} fps configured/negotiated (>{:.1}% deviation held for {} consecutive report windows, ~{}s — beyond the {}s chronic bar) — USB-reset the capture device (see #971, #909, #717)",
                                    cap_fps,
                                    configured_capture_fps,
                                    sustained_rate_tolerance_pct,
                                    consecutive_sustained_breaches,
                                    consecutive_sustained_breaches as u64 * 5,
                                    camera_box::capture_rate_health::CHRONIC_SUSTAINED_WARN_WINDOWS
                                        as u64
                                        * 5
                                );
                            }

                            // #663/#1149 — self-heal via the shared `attempt_self_heal` helper: the
                            // #656 fix (a manual USB reset) is only TEMPORARY — the same defect
                            // recurred within hours, three times in one day (live incident).
                            // Rate-limited + escalating automatic USB reset (see the
                            // capture_rate_selfheal module doc for the full design). This
                            // load→decide→save→reset→exit sequence is shared byte-for-byte with the
                            // #1128 grabber-STUCK trigger below via the ONE #1149 helper.
                            let now_epoch_s = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            if let Some(code) = camera_box::capture_rate_selfheal::attempt_self_heal(
                                capture_rate_selfheal_enabled, // #1311 default OFF = ALERT-ONLY
                                &device_path_owned,
                                grabber_model,
                                now_epoch_s,
                                std::path::Path::new(camera_box::capture_rate_selfheal::STATE_PATH),
                                &camera_box::capture_rate_selfheal::CAPTURE_RATE_SELF_HEAL_MESSAGES,
                                camera_box::capture_rate_selfheal::perform_usb_reset,
                            ) {
                                running_capture.store(false, Ordering::Relaxed);
                                pending_self_heal_exit_code = Some(code);
                            }
                        }

                        // #1128 — feed this 5 s window into the grabber-STUCK detector (over-rate
                        // AND persistent corrupted). Runs every window regardless of the #656/#971
                        // bands above. On STUCK: ALWAYS log the `#1128 grabber STUCK` marker
                        // (report-only, no I/O — the dev1 alert watchdog greps it); the actual USB
                        // re-auth is gated OFF by default and, when enabled, reuses the SAME #663
                        // rate-limited state so the two triggers share the 600 s throttle +
                        // escalation. Guarded by `pending_self_heal_exit_code.is_none()` so it
                        // never double-resets in a window the #971 chronic band already fired.
                        if let camera_box::grabber_stuck::GrabberStuckVerdict::Stuck {
                            captured_fps,
                            corrupted_delta,
                            windows,
                        } = grabber_stuck_tracker.observe(cap_fps, corrupted)
                        {
                            tracing::warn!(
                                "{}",
                                camera_box::grabber_stuck::stuck_warn_message(
                                    &device_path_owned,
                                    captured_fps,
                                    corrupted_delta,
                                    windows,
                                )
                            );
                            if grabber_stuck_selfheal_enabled
                                && pending_self_heal_exit_code.is_none()
                            {
                                let now_epoch_s = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0);
                                if let Some(code) =
                                    camera_box::capture_rate_selfheal::attempt_self_heal(
                                        true, // #1311 grabber-STUCK is gated by its own `if` above
                                        &device_path_owned,
                                        grabber_model,
                                        now_epoch_s,
                                        std::path::Path::new(
                                            camera_box::capture_rate_selfheal::STATE_PATH,
                                        ),
                                        &camera_box::capture_rate_selfheal::GRABBER_STUCK_SELF_HEAL_MESSAGES,
                                        camera_box::capture_rate_selfheal::perform_usb_reset,
                                    )
                                {
                                    running_capture.store(false, Ordering::Relaxed);
                                    pending_self_heal_exit_code = Some(code);
                                }
                            }
                        }

                        // #1193 — feed this 5 s window into the sustained OVER-RATE detector: a
                        // majority of the per-second capture buckets at/above the over-rate floor
                        // AND dupe-victim shed churn (the drained `window_dupe_shed`), both held for
                        // ~5 min. This is the cam2 ShadowCast state whose manual USB re-auth cure
                        // decays in ~2h and which the #656/#971 + #1128 triggers all miss. On
                        // OverRate the `#1193 grabber OVER-RATE` marker is ALWAYS logged
                        // (report-only, no I/O — a future dev1 watchdog would grep it); the actual
                        // USB re-auth reuses the SAME shared self-heal throttle path, is gated OFF
                        // by default (CAMERA_BOX_GRABBER_OVERRATE_SELFHEAL), guarded by
                        // `pending_self_heal_exit_code.is_none()` (never double-reset a window
                        // another band already fired), AND additionally by a 30-min per-trigger
                        // cooldown floor checked against the SHARED state file — stricter than the
                        // 10-min shared throttle, so the other two triggers stay untouched. Since
                        // #1201 the whole gated sequence is the shared
                        // capture_rate_selfheal::attempt_floored_self_heal wrapper.
                        if let camera_box::capture_overrate::CaptureOverRateVerdict::OverRate {
                            captured_max_bucket,
                            dupe_shed,
                            windows,
                        } = over_rate_tracker
                            .observe(&emit_ring.capture_buckets(), window_dupe_shed)
                        {
                            tracing::warn!(
                                "{}",
                                camera_box::capture_overrate::over_rate_warn_message(
                                    &device_path_owned,
                                    captured_max_bucket,
                                    dupe_shed,
                                    windows,
                                )
                            );
                            if let Some(code) =
                                camera_box::capture_rate_selfheal::attempt_floored_self_heal(
                                    over_rate_selfheal_enabled,
                                    pending_self_heal_exit_code.is_none(),
                                    camera_box::capture_overrate::OVERRATE_MIN_HEAL_INTERVAL_S,
                                    &device_path_owned,
                                    grabber_model,
                                    std::path::Path::new(
                                        camera_box::capture_rate_selfheal::STATE_PATH,
                                    ),
                                    &camera_box::capture_rate_selfheal::OVER_RATE_SELF_HEAL_MESSAGES,
                                    camera_box::capture_rate_selfheal::perform_usb_reset,
                                )
                            {
                                running_capture.store(false, Ordering::Relaxed);
                                pending_self_heal_exit_code = Some(code);
                            }
                        }

                        // #1200 — feed this 5 s window's capture-side byte-identical dupe fraction
                        // into the latch-halving detector: healthy 30fps-into-60fps is ~0.5,
                        // latch-halved is ~0.75 (each unique frame captured ~4x at a correct 60fps
                        // pace, 15 unique/s). The #1193 over-rate (0 over-rate, 0 shed) and #1128
                        // STUCK (0 corrupted) triggers both miss it. On Halved the `#1200 grabber
                        // LATCH-HALVING` marker is ALWAYS logged (report-only, no I/O — a future
                        // dev1 watchdog would grep it); the actual USB re-auth reuses the SAME
                        // shared self-heal throttle path, is gated OFF by default
                        // (CAMERA_BOX_GRABBER_HALVING_SELFHEAL), guarded by
                        // `pending_self_heal_exit_code.is_none()` (never double-reset a window
                        // another band already fired), AND additionally by a 30-min per-trigger
                        // cooldown floor checked against the SHARED state file — since #1201 the
                        // whole gated sequence is the shared
                        // capture_rate_selfheal::attempt_floored_self_heal wrapper. The re-auth
                        // cure is UNPROVEN for this state (it did NOT cure cam3 on 2026-08-25), so
                        // the marker's detection value is the real deliverable.
                        if let camera_box::capture_latch_halving::CaptureLatchHalvingVerdict::Halved {
                            dupe_fraction,
                            dupe_captures,
                            total_captures,
                            windows,
                        } = latch_halving_tracker
                            .observe(window_dupe_captures, window_total_captures)
                        {
                            tracing::warn!(
                                "{}",
                                camera_box::capture_latch_halving::latch_halving_warn_message(
                                    &device_path_owned,
                                    dupe_fraction,
                                    dupe_captures,
                                    total_captures,
                                    windows,
                                )
                            );
                            if let Some(code) =
                                camera_box::capture_rate_selfheal::attempt_floored_self_heal(
                                    latch_halving_selfheal_enabled,
                                    pending_self_heal_exit_code.is_none(),
                                    camera_box::capture_latch_halving::HALVING_MIN_HEAL_INTERVAL_S,
                                    &device_path_owned,
                                    grabber_model,
                                    std::path::Path::new(
                                        camera_box::capture_rate_selfheal::STATE_PATH,
                                    ),
                                    &camera_box::capture_rate_selfheal::LATCH_HALVING_SELF_HEAL_MESSAGES,
                                    camera_box::capture_rate_selfheal::perform_usb_reset,
                                )
                            {
                                running_capture.store(false, Ordering::Relaxed);
                                pending_self_heal_exit_code = Some(code);
                            }
                        }

                        // #299 — log the most recent chroma sample alongside the fps report.
                        // A "grayscale" line here means the capture card is delivering
                        // monochrome frames — the automatic regression signal for colour-capture.
                        // Skipped until the first sample lands (no false cold-start reading).
                        if let Some((u_dev, v_dev)) = last_chroma {
                            let colour_label = if camera_box::capture::is_color_frame(u_dev, v_dev)
                            {
                                "colour"
                            } else {
                                "grayscale (source likely monochrome)"
                            };
                            // #1079 — report-only spatial-roughness term BEFORE the `-> label`,
                            // so both existing consumers (splitter-health.sh, verify-device.sh)
                            // keep matching the `-> colour|grayscale` tail unchanged while the
                            // dev1 watchdog can now read `rough=` to catch the Elgato purple-noise
                            // no-signal mode (colourful, structureless) the label alone misses.
                            let rough = last_roughness.unwrap_or(0.0);
                            tracing::info!(
                                "capture chroma: u_dev={:.1} v_dev={:.1} rough={:.1} -> {}",
                                u_dev,
                                v_dev,
                                rough,
                                colour_label
                            );
                        }
                        // Issue 1430 -- a SEPARATE line, so the `capture chroma:` consumers
                        // (verify-device, splitter-health, the splitter-port watchdog, the optical
                        // preflight) keep their exact line.
                        if let Some(levels) = last_luma {
                            tracing::info!("capture luma: {} (issue 1430)", levels.describe());
                        }

                        frame_count = 0;
                        emit_count = 0;
                        // #1200 — reset the per-window dupe counters. prev_capture_hash is NOT reset
                        // (it persists across windows so a window-boundary frame can still be seen
                        // as a dupe of the previous window's last capture).
                        window_dupe_captures = 0;
                        window_total_captures = 0;
                        last_report = std::time::Instant::now();
                    }

                    // #297 — the NDI re-announce check runs on the `ndi-send` thread, which owns
                    // the sender (vstack#97 item 5).

                    // Issue 1540 -- read the JPEG XS sender's newest published window at most once
                    // a second (it publishes every 5 s and holds that mutex only for a copy), so no
                    // window is replaced unread; the sequence number counts any that were.
                    if camera_box::cambox_video_stats::poll_due(
                        &mut last_jxs_poll,
                        std::time::Instant::now(),
                    ) {
                        if let Some(link) = jxs_sender.as_ref() {
                            link.poll(|window| video_counters.note_jxs_poll(window));
                        }
                    }
                }
                Err(e) => {
                    tracing::error!("Failed to capture frame: {}", e);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        }
        // #275b — close the burn ring so the burn thread's recv loop ends and it drains the last
        // queued frames. Dropping the producer closes the channel.
        #[cfg(feature = "probe")]
        drop(burn_ring);

        // #279 FIX 2 — flush + close the grab recording BEFORE joining the burn thread. The grab
        // sink is independent of the burn thread, and the join can briefly block on the burn
        // thread's final NDI sends (a momentarily stalled strih OBS). Flushing grab first
        // guarantees the recording is complete and the sidecar rows reach dev1/disk even if the
        // burn-thread join lags — the truncated-grab half of the wedge this fix targets.
        if let Some(rec) = grab_recorder.take() {
            rec.finish();
        }

        // vstack#97 item 5 — stop the `ndi-send` thread: dropping the hand-off wakes it, and the NDI
        // sender it owns is destroyed with it.
        // The join is bounded: a send blocked behind a hung receiver must not hold up the
        // self-heal exit and the stats sidecar below.
        drop(ndi_handoff);
        if let Some(h) = ndi_send_handle.take() {
            match camera_box::ndi_send_thread::join_within(h, std::time::Duration::from_secs(2)) {
                camera_box::ndi_send_thread::Joined::Done => {}
                camera_box::ndi_send_thread::Joined::Panicked => {
                    tracing::error!("vstack#97 ndi-send thread panicked during shutdown")
                }
                camera_box::ndi_send_thread::Joined::StillRunning => {
                    ndi_left.store(true, Ordering::Relaxed);
                    tracing::warn!(
                        "vstack#97 ndi-send thread still in an NDI send after 2 s at shutdown; left detached, the process exit ends it"
                    )
                }
            }
        }

        // #275b — join the burn thread so the last queued frames are rendered + sent and the NDI
        // sender it owns is destroyed cleanly before shutdown continues.
        #[cfg(feature = "probe")]
        if let Some(h) = burn_handle.take() {
            if let Err(e) = h.join() {
                tracing::error!("#275b cam1-burn thread panicked during shutdown: {:?}", e);
            }
        }
        // #280 — pool audit: how many frame buffers were ever ALLOCATED (vs one `to_vec` per
        // emitted frame before this change) and how many sit idle now. A small allocation count
        // against a long run is the proof the pool recycled instead of churning per-frame heap.
        #[cfg(feature = "probe")]
        if burn_run_id.is_some() {
            tracing::info!(
                "#280 cam1-burn buffer pool: {} total buffers allocated, {} idle at shutdown (recycled across the run instead of per-frame to_vec)",
                burn_pool.allocations(),
                burn_pool.free_len()
            );
        }
        // cam2→cam1 LOSS sidecar: write cam1's final V4L2 capture-drop count so the verdict
        // reports the camera-leg loss (a non-fatal best effort — a write failure only means
        // the verdict can't report cam2→cam1 loss, it must not abort the shutdown).
        if let Some(path) = &capture_stats_path {
            match capture.write_capture_stats(path) {
                Ok(()) => tracing::info!(
                    "cam2→cam1 LOSS sidecar written: {} ({} V4L2 capture-drops over {} captured)",
                    path,
                    capture.dropped_captures(),
                    capture.frames_captured()
                ),
                Err(e) => tracing::error!("failed to write cam2→cam1 capture-stats sidecar: {e:#}"),
            }
        }

        // #663 — self-heal exit, AFTER all the shutdown cleanup above has run (burn ring drain,
        // grab-recorder flush, burn-thread join, capture-stats sidecar write). The run ends
        // with this thread, so the process must exit here, with the trigger's own code, to restart
        // via systemd's `Restart=always`.
        if let Some(code) = pending_self_heal_exit_code {
            tracing::warn!(
                "#663 self-heal: shutdown cleanup complete — exiting now (code {})",
                code
            );
            start_mark::take_back();
            std::process::exit(code);
        }
    })?;

    tracing::info!("Streaming started. Press Ctrl+C to stop.");
    while running.load(Ordering::Relaxed) && !capture_handle.is_finished() {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    started.threads.push(("capture", capture_handle));
    if running.load(Ordering::Relaxed) {
        anyhow::bail!("the capture thread ended by itself (its panic is above)");
    }
    tracing::info!("the capture side stops");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// #685 follow-up: a live regression guard for the exact bug that let cam1 keep
    /// self-heal-resetting on its own normal wobble even AFTER the #685 binary was
    /// deployed — `os_hostname()` must actually reach the real `gethostname(2)` value
    /// (non-empty on any real machine, incl. this test runner), not silently degrade to
    /// the empty-string failure path every time.
    #[test]
    fn os_hostname_returns_a_real_non_empty_value() {
        let h = os_hostname();
        assert!(
            !h.is_empty(),
            "gethostname(2) must resolve to a real hostname on any machine that can run this test"
        );
    }

    #[test]
    fn test_args_parse_default() {
        // Test that default values are correct
        let args = Args::try_parse_from(["camera-box"]).unwrap();
        assert_eq!(args.config, PathBuf::from("/etc/camera-box/config.toml"));
        assert!(args.device.is_none());
        assert!(args.display_source.is_none());
        assert_eq!(args.fb_device, "/dev/fb0");
        assert!(!args.debug);
        // #289 — the IRQ-affinity ExecStartPre helper flag is OFF by default
        // (a normal `camera-box` run never touches /proc/irq).
        assert!(!args.setup_irq_affinity);
    }

    #[test]
    fn test_args_parse_with_device() {
        let args = Args::try_parse_from(["camera-box", "--device", "/dev/video2"]).unwrap();
        assert_eq!(args.device, Some("/dev/video2".to_string()));
    }

    #[test]
    fn test_args_parse_with_config() {
        let args = Args::try_parse_from(["camera-box", "-c", "/custom/config.toml"]).unwrap();
        assert_eq!(args.config, PathBuf::from("/custom/config.toml"));
    }

    #[test]
    fn test_args_parse_with_display() {
        let args =
            Args::try_parse_from(["camera-box", "--display", "STRIH-SNV (interkom)"]).unwrap();
        assert_eq!(
            args.display_source,
            Some("STRIH-SNV (interkom)".to_string())
        );
    }

    #[test]
    fn test_args_parse_debug_flag() {
        let args = Args::try_parse_from(["camera-box", "--debug"]).unwrap();
        assert!(args.debug);
    }

    #[test]
    fn test_args_record_grab_off_by_default() {
        // #105 node 2: --record-grab is OFF unless given (normal operation unaffected).
        let args = Args::try_parse_from(["camera-box"]).unwrap();
        assert!(args.record_grab.is_none());
        assert_eq!(args.record_grab_ts, "/tmp/cam1-grab-ts.csv");
    }

    #[test]
    fn test_args_record_grab_tcp_dest_and_sidecar() {
        let args = Args::try_parse_from([
            "camera-box",
            "--record-grab",
            "tcp://192.0.2.21:9099",
            "--record-grab-ts",
            "/tmp/grab.csv",
        ])
        .unwrap();
        assert_eq!(args.record_grab.as_deref(), Some("tcp://192.0.2.21:9099"));
        assert_eq!(args.record_grab_ts, "/tmp/grab.csv");
    }

    #[test]
    fn test_args_parse_fb_device() {
        let args = Args::try_parse_from(["camera-box", "--fb-device", "/dev/fb1"]).unwrap();
        assert_eq!(args.fb_device, "/dev/fb1");
    }

    #[test]
    fn test_args_command_valid() {
        // Ensure the command can be built
        Args::command().debug_assert();
    }

    #[test]
    fn test_args_all_options() {
        let args = Args::try_parse_from([
            "camera-box",
            "-c",
            "/custom/config.toml",
            "-d",
            "/dev/video3",
            "--display",
            "NDI Source",
            "--fb-device",
            "/dev/fb1",
            "--debug",
        ])
        .unwrap();

        assert_eq!(args.config, PathBuf::from("/custom/config.toml"));
        assert_eq!(args.device, Some("/dev/video3".to_string()));
        assert_eq!(args.display_source, Some("NDI Source".to_string()));
        assert_eq!(args.fb_device, "/dev/fb1");
        assert!(args.debug);
    }

    /// camera-box issue 1566: the in-program intercom left the crate; its flags are gone.
    #[test]
    fn the_intercom_flags_are_gone() {
        assert!(Args::try_parse_from(["camera-box", "--intercom", "cam2"]).is_err());
    }

    // --- #528: resolve_display_config — the HDMI cameraman preview is UNCONDITIONAL ------------
    //
    // The reported bug: cam1 had no `--display` CLI flag and no `[display]` config.toml section,
    // so the display thread never started at all — no cameraman preview, at all, ever. The fix
    // makes every cambox preview `DEFAULT_DISPLAY_SOURCE` unless a CLI flag or config section
    // explicitly overrides it, and adds a single opt-out (`CAMERA_BOX_NO_DISPLAY`) for the E2E
    // harness's QR painter to reclaim /dev/fb0.

    #[test]
    fn resolve_display_config_defaults_to_the_fleet_wide_interkom_source_when_unconfigured() {
        // #528 headline: NO CLI flag, NO config.toml [display] section (cam1's exact live state
        // before this fix) must still resolve to a display config — never `None`.
        let cfg = resolve_display_config(None, "/dev/fb0", None, false).expect(
            "the HDMI cameraman preview must be unconditional — Some even with no CLI flag and \
             no [display] config section (#528: this was the exact cam1 bug)",
        );
        assert_eq!(cfg.source_name, DEFAULT_DISPLAY_SOURCE);
        // #1362 / issue 1414: the preferred preview source is the SNV strih's interkom output.
        assert_eq!(cfg.source_name, "STRIH-SNV (interkom)");
        assert_eq!(cfg.fb_device, "/dev/fb0");
        assert_eq!(cfg.find_timeout_secs, 30);
    }

    #[test]
    fn resolve_display_config_cli_flag_overrides_the_default() {
        let cfg = resolve_display_config(Some("Custom Source"), "/dev/fb1", None, false)
            .expect("Some when an explicit --display source is given");
        assert_eq!(cfg.source_name, "Custom Source");
        assert_eq!(cfg.fb_device, "/dev/fb1");
    }

    #[test]
    fn resolve_display_config_config_toml_overrides_the_default_when_no_cli_flag() {
        let display = DisplayConfig {
            source: "Config Source".to_string(),
            fb_device: "/dev/fb2".to_string(),
        };
        let cfg = resolve_display_config(None, "/dev/fb0", Some(&display), false)
            .expect("Some when a config.toml [display] section is given");
        assert_eq!(cfg.source_name, "Config Source");
        assert_eq!(cfg.fb_device, "/dev/fb2");
    }

    #[test]
    fn resolve_display_config_cli_flag_wins_over_config_toml() {
        // Pre-existing precedence rule (unchanged by #528): CLI overrides config.
        let display = DisplayConfig {
            source: "Config Source".to_string(),
            fb_device: "/dev/fb2".to_string(),
        };
        let cfg = resolve_display_config(Some("CLI Source"), "/dev/fb1", Some(&display), false)
            .expect("Some");
        assert_eq!(cfg.source_name, "CLI Source");
        assert_eq!(cfg.fb_device, "/dev/fb1");
    }

    #[test]
    fn resolve_display_config_no_display_opt_out_disables_display_entirely() {
        // #528: rig-mode.sh test sets CAMERA_BOX_NO_DISPLAY so the QR painter can reliably own
        // /dev/fb0 — this must win even when a CLI flag or config section is also present,
        // replacing the old "bare ExecStart == no display thread" toggle that #528 breaks.
        assert!(resolve_display_config(Some("Whatever"), "/dev/fb0", None, true).is_none());
        assert!(resolve_display_config(None, "/dev/fb0", None, true).is_none());
        let display = DisplayConfig {
            source: "Config Source".to_string(),
            fb_device: "/dev/fb2".to_string(),
        };
        assert!(resolve_display_config(None, "/dev/fb0", Some(&display), true).is_none());
    }
}
