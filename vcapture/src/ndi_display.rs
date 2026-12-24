//! NDI Display - receives NDI stream and displays on local HDMI output
//!
//! This module provides a simple NDI receiver that displays video on the local
//! framebuffer. Designed to run at low priority to not interfere with the
//! camera capture/send pipeline.

use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::camera_config::Library;
use crate::capture_power::sleep_while;
use crate::display::{connected_connectors, FramebufferDisplay};
use crate::display_status::{DisplayPhase, DisplayStatus};
use crate::ndi::{NdiFinder, NdiReceiver, RecvOptions};
use crate::ndi_library_choice::NdiLibraryChoice;
use crate::preview_layout::{
    draw_faces, draw_panels, draw_scaled, draw_tiles, faces_log_line, feed_change, fetch_faces,
    fetch_panels, fresh_faces, panels_log_line, tile_due, tile_row_stride, write_error_due, Faces,
    FeedChange, Layout, Mailbox, PanelPoll, PanelUpdate, Picture, Put, Rect, Screen,
    AUTOFOCUS_ADDR, FACES_EVERY,
};
use crate::preview_source::{
    pick_preview_source, preview_log_level, preview_log_line, resolve_followed_preview_source,
    strih_lan_log_line, PreviewLogLevel, PreviewResolution, DEFAULT_PREVIEW_SOURCE, STRIH_DNS_NAME,
};
use crate::preview_tap::{PreviewSource, PreviewTap, TapFrame};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// DRM sysfs class dir whose connector `status` files report monitor presence (#135).
const DRM_CLASS_DIR: &str = "/sys/class/drm";

/// Re-poll the connector status every N delivered frames (~1s at 30fps). A plain
/// sysfs read is cheap, but no need to do it every frame.
const CONNECTOR_RECHECK_FRAMES: u64 = 30;

/// NDI display configuration
#[derive(Clone)]
pub struct NdiDisplayConfig {
    /// PREFERRED NDI source name, matched EXACTLY (no longer a substring). When it is not on the
    /// LAN the display falls back to the one discovered `STRIH-<box> (interkom)` output, but only
    /// after the whole find window (#1362, `crate::preview_source`).
    pub source_name: String,
    /// Framebuffer device path
    pub fb_device: String,
    /// Timeout for finding NDI source (seconds)
    pub find_timeout_secs: u32,
}

/// What the preview's receivers go by: where the picture comes from, and which library receives it
/// (vstack#154).
#[derive(Clone)]
struct Feed {
    config: NdiDisplayConfig,
    library: Arc<NdiLibraryChoice>,
}

impl Default for NdiDisplayConfig {
    fn default() -> Self {
        Self {
            source_name: String::new(),
            fb_device: "/dev/fb0".to_string(),
            find_timeout_secs: 30,
        }
    }
}

/// Severity for a "no frames received" gap on the display NDI receiver.
///
/// #130: on a camera with no NDI display feed (e.g. cam2, where the display source
/// never delivers), the receiver legitimately polls `Ok(None)` for long stretches
/// while capture/emit run at a steady 30 fps. The old code unconditionally logged
/// `WARN: NDI display: No frames received for 5 seconds`, flooding the journal during
/// perfectly normal operation. A no-frame gap is only worth a WARN if the display had
/// previously been receiving frames and then STALLED (a genuine total-stall signal);
/// a receiver that has never delivered a frame is simply "source not feeding this
/// display" — a benign DEBUG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoFrameLevel {
    /// Benign: never received a frame on this connection — log at DEBUG.
    Debug,
    /// Genuine stall: was receiving frames, then stopped — log at WARN.
    Warn,
}

/// Decide the log severity for a "no frames" gap. WARN only when the receiver had
/// actually been delivering frames before the gap (a real stall); otherwise DEBUG
/// (the source simply isn't feeding this display — normal on a monitor-less cam).
pub fn no_frame_log_level(frames_received_on_connection: u64) -> NoFrameLevel {
    if frames_received_on_connection > 0 {
        NoFrameLevel::Warn
    } else {
        NoFrameLevel::Debug
    }
}

/// Decide whether the connector-presence diagnostic should be logged NOW, given the
/// currently-observed presence and the last presence value we logged (`None` = never
/// logged). A log is due on the very first observation (initial state) and on every
/// subsequent change; an unchanged state is not re-logged (#130: no log flood).
///
/// #244: this is the testable core of the connector-state diagnostic. The caller invokes
/// `log_connector_state` once BEFORE the inner frame loop so a monitor-less cam whose NDI
/// source never delivers a frame STILL emits the initial "no monitor — skipping render"
/// line — the old code logged only inside the `Ok(Some(frame))` arm, so a zero-frame run
/// never emitted it despite the comment claiming a boot-with-monitor-unplugged run would.
pub fn connector_log_due(present: bool, last_logged: Option<bool>) -> bool {
    last_logged != Some(present)
}

/// Emit the connector-presence diagnostic if it is due (initial state, or a change since
/// the last logged state), updating `logged` to the current state when it logs. Called
/// once before the inner frame loop (so the initial state is logged even with zero frames,
/// #244) and again on every connector re-poll inside the loop.
fn log_connector_state(present: bool, logged: &mut Option<bool>) {
    if !connector_log_due(present, *logged) {
        return;
    }
    if present {
        tracing::info!("NDI display: monitor connected — rendering");
    } else {
        tracing::info!(
            "NDI display: no monitor connected (DRM status=disconnected) — skipping render to avoid upscaling to a phantom framebuffer"
        );
    }
    *logged = Some(present);
}

/// #528: the single connector-presence gate shared by BOTH the outer reconnection loop's
/// connect-decision AND the inner frame loop's mid-stream recheck. A cambox with no monitor
/// attached must neither CONNECT the NDI receiver (previously it connected unconditionally and
/// only gated the *render* — wasted network/decode on every monitor-less box) nor KEEP it
/// connected once a monitor is unplugged mid-stream. `true` (a monitor is present) means it is
/// safe to connect/keep pulling frames; `false` means idle-poll instead of connecting, or drop
/// the receiver instead of merely skipping the render.
pub fn should_pull_ndi(connector_present: bool) -> bool {
    connector_present
}

/// Resolve `strih.lan` with the system resolver (issue 1431): its first IPv4 address, else its
/// first address, else `None` (the preview then keeps the issue-1362 name rules).
fn resolve_strih_lan() -> Option<std::net::IpAddr> {
    use std::net::ToSocketAddrs;
    let addrs: Vec<std::net::IpAddr> = (STRIH_DNS_NAME, 0)
        .to_socket_addrs()
        .map(|it| it.map(|a| a.ip()).collect())
        .unwrap_or_default();
    addrs
        .iter()
        .copied()
        .find(std::net::IpAddr::is_ipv4)
        .or_else(|| addrs.first().copied())
}

/// Issue 1569 (owner 2.12.2026, a cambox as the program monitor): does this display follow the
/// strih behind `strih.lan` (issue 1431)? Only the fleet-wide cameraman preview does, the default
/// `STRIH-SNV (interkom)`. An explicit other source (cam2's EVENT `--display "STRIH-SNV (2ME PGM)"`)
/// is taken by its exact name: the strih.lan rule picks only a strih INTERKOM output, so following
/// it would show the interkom instead of the program.
pub fn follows_strih_lan(preferred: &str) -> bool {
    preferred == crate::preview_source::DEFAULT_PREVIEW_SOURCE
}

/// vstack#106: read the connectors, note them for video.json, and whether to render (`None`, an
/// unknown sysfs layout, renders: never silently go dark).
fn poll_connectors(status: &DisplayStatus) -> bool {
    let connectors = connected_connectors(DRM_CLASS_DIR);
    let present = connectors.as_ref().is_none_or(|c| !c.is_empty());
    status.note_connectors(connectors);
    present
}

/// vstack#106: one framebuffer write, noted for video.json (a frame presented, or the error).
fn note_write(status: &DisplayStatus, result: &Result<()>) {
    match result {
        Ok(()) => status.note_presented(std::time::Instant::now()),
        Err(e) => status.note_write_error(&e.to_string(), std::time::Instant::now()),
    }
}

/// Issue 1501: show the local camera from `tap` while its switch says local. Returns when the
/// switch moves on (or on shutdown). Renders only with a monitor present, and
/// sleeps 10 ms when the tap holds no newer frame.
fn render_local_preview(
    display: &mut FramebufferDisplay,
    tap: &PreviewTap,
    running: &AtomicBool,
    connector_present: &mut bool,
    logged_connector_state: &mut Option<bool>,
    status: &DisplayStatus,
) {
    tracing::info!("preview: showing the LOCAL camera (double press, issue 1501)");
    status.note_phase(DisplayPhase::Local);
    let mut frame = TapFrame::default();
    let mut shown: u64 = 0;
    let mut last_check = std::time::Instant::now();
    while running.load(Ordering::Relaxed) && tap.switch().source() == PreviewSource::Local {
        if last_check.elapsed() >= std::time::Duration::from_secs(1) {
            *connector_present = poll_connectors(status);
            status.note_phase(if *connector_present {
                DisplayPhase::Local
            } else {
                DisplayPhase::NoMonitor
            });
            log_connector_state(*connector_present, logged_connector_state);
            last_check = std::time::Instant::now();
        }
        if !*connector_present || !tap.take_newer(&mut frame) {
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        let written = display.display_frame(&frame.data, frame.width, frame.height, frame.fourcc);
        note_write(status, &written);
        if let Err(e) = written {
            if shown.is_multiple_of(300) {
                tracing::warn!("Display write failed (monitor disconnected?): {}", e);
            }
        }
        shown += 1;
    }
    let (stored, busy, malformed) = tap.counters();
    tracing::info!(
        "preview: leaving the LOCAL camera for {} after {} local frames (tap stored={} busy_skips={} malformed={})",
        match tap.switch().source() {
            PreviewSource::Local => "the shutdown",
            next => next.describe(),
        },
        shown,
        stored,
        busy,
        malformed
    );
}

/// vstack#119: layout 3's strih tiles. One thread for the whole display loop, so a monitor that
/// comes and goes, or a press during an NDI search (a find window of up to 30 s cannot be cut
/// short), never stacks receivers. It holds a receiver only while `want` is set.
struct TileFeed {
    thread: std::thread::JoinHandle<()>,
    want: Arc<AtomicBool>,
    /// The newest tile row, [`tile_row_stride`] bytes per row (the layout's width, not the
    /// screen's).
    tiles: Arc<Mailbox>,
    seen: u64,
}

impl TileFeed {
    /// Spawned from the display thread, so it keeps its nice 19 and its cores off the capture
    /// core. None when no thread can be had (logged); the next showing of layout 3 tries again.
    fn start(feed: &Feed, running: &Arc<AtomicBool>, lay: Layout) -> Option<Self> {
        let want = Arc::new(AtomicBool::new(false));
        let tiles = Arc::new(Mailbox::default());
        let stride = tile_row_stride(&lay);
        let feed = Feed {
            config: tile_feed_config(&feed.config),
            library: Arc::clone(&feed.library),
        };
        let (w, t, r) = (Arc::clone(&want), Arc::clone(&tiles), Arc::clone(running));
        let thread = std::thread::Builder::new()
            .name("preview-tiles".into())
            .spawn(move || run_tile_feed(&feed, &r, &w, &t, lay, stride))
            .map_err(|e| tracing::warn!("preview: layout 3 shows no strih tiles, no thread: {}", e))
            .ok()?;
        Some(Self {
            thread,
            want,
            tiles,
            seen: 0,
        })
    }
}

/// vstack#119: the receiver settings of layout 3's tiles: `config`'s, on the interkom. The tiles
/// are the interkom's quadrants, so a box whose preview shows another source (an explicit
/// `--display`, cam2's program monitor) still cuts them from the interkom.
fn tile_feed_config(config: &NdiDisplayConfig) -> NdiDisplayConfig {
    NdiDisplayConfig {
        source_name: DEFAULT_PREVIEW_SOURCE.to_string(),
        ..config.clone()
    }
}

/// vstack#119: receive the strih interkom feed and cut it into layout 3's tile row while `want`
/// is set, until `running` ends. Without `want` it holds no receiver (#528).
fn run_tile_feed(
    feed: &Feed,
    running: &AtomicBool,
    want: &AtomicBool,
    tiles: &Mailbox,
    lay: Layout,
    stride: usize,
) {
    let (mut last_resolution, mut last_strih_lan) = (None, None);
    let rows = lay.tile_row.h as usize;
    let mut row = vec![0u8; stride * rows];
    let wanted = || running.load(Ordering::Relaxed) && want.load(Ordering::Relaxed);
    while running.load(Ordering::Relaxed) {
        if !wanted() {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut receiver = match connect_preview_receiver(
            feed,
            running,
            None,
            &mut last_resolution,
            &mut last_strih_lan,
        ) {
            Ok(r) => r,
            Err(_) if !running.load(Ordering::Relaxed) => break,
            Err(_) if feed.library.moves_on() => continue,
            Err(e) => {
                tracing::warn!("preview: layout 3 tiles: {}, retrying in 5 s", e);
                for _ in 0..50 {
                    if !wanted() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
        };
        tracing::info!(
            "preview: layout 3 tiles from '{}' (vstack#119)",
            receiver.source_name()
        );
        let (mut last_frame, mut last_cut) = (Instant::now(), None);
        while wanted() && !feed.library.moves_on() {
            match receiver.capture_held_video(100) {
                Ok(Some(v)) => {
                    let now = Instant::now();
                    last_frame = now;
                    // a 60 fps interkom: every second picture (memory traffic, vstack#95)
                    if !tile_due(last_cut, now) {
                        continue;
                    }
                    last_cut = Some(now);
                    let picture = Picture {
                        data: v.data(),
                        width: v.width(),
                        height: v.height(),
                        stride: v.stride(),
                        fourcc: v.fourcc(),
                    };
                    row.resize(stride * rows, 0);
                    draw_tiles(&picture, &lay, &mut row, stride);
                    drop(v);
                    tiles.put(&mut row);
                }
                Ok(None) if last_frame.elapsed() < Duration::from_secs(10) => {}
                Ok(None) => {
                    tracing::warn!("preview: layout 3 tiles: no frame for 10 s, reconnecting");
                    break;
                }
                Err(e) => {
                    tracing::warn!("preview: layout 3 tiles: {}, reconnecting", e);
                    break;
                }
            }
        }
    }
}

/// vstack#119: autofocus's faces and panels for layout 3, read while the feed lives. The poll
/// thread is not joined: one turn takes at most two 200 ms reads, so a stopped poll is gone
/// within half a second and the display never waits for it.
struct AutofocusFeed {
    stop: Arc<AtomicBool>,
    faces: Arc<Mutex<Option<(Faces, Instant)>>>,
    /// Both panels as autofocus sends them; an empty buffer blacks them out.
    panels: Arc<Mailbox>,
    panels_seen: u64,
}

impl AutofocusFeed {
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let faces = Arc::new(Mutex::new(None));
        let panels = Arc::new(Mailbox::default());
        let (st, fa, pa) = (Arc::clone(&stop), Arc::clone(&faces), Arc::clone(&panels));
        if let Err(e) = std::thread::Builder::new()
            .name("preview-af".into())
            .spawn(move || run_autofocus_poll(&st, &fa, &pa))
        {
            tracing::warn!(
                "preview: layout 3 draws no faces and no panels, no thread: {}",
                e
            );
        }
        Self {
            stop,
            faces,
            panels,
            panels_seen: 0,
        }
    }
}

impl Drop for AutofocusFeed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// vstack#119: read autofocus's faces and side panels every [`FACES_EVERY`] until `stop`. The
/// panels are asked for with their ETag, so unchanged ones cost a 304 and no copy.
fn run_autofocus_poll(
    stop: &AtomicBool,
    faces: &Mutex<Option<(Faces, Instant)>>,
    panels: &Mailbox,
) {
    let addr = std::net::SocketAddr::from(AUTOFOCUS_ADDR);
    let timeout = Duration::from_millis(200);
    let (mut faces_answered, mut panels_answered) = (None, None);
    let mut poll = PanelPoll::default();
    while !stop.load(Ordering::Relaxed) {
        let got = fetch_faces(addr, timeout);
        if let Some(line) = faces_log_line(faces_answered, got.is_some()) {
            tracing::info!("{}", line);
            faces_answered = Some(got.is_some());
        }
        if let Some(f) = got {
            *faces.lock().unwrap_or_else(|p| p.into_inner()) = Some((f, Instant::now()));
        }
        let reply = fetch_panels(addr, timeout, poll.etag());
        if let Some(line) = panels_log_line(panels_answered, reply.is_some()) {
            tracing::info!("{}", line);
            panels_answered = Some(reply.is_some());
        }
        match poll.answered(reply, Instant::now()) {
            PanelUpdate::Draw(mut pixels) => panels.put(&mut pixels),
            PanelUpdate::Clear => panels.put(&mut Vec::new()),
            PanelUpdate::Keep => {}
        }
        let slept = Instant::now();
        while slept.elapsed() < FACES_EVERY && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

/// The framebuffer writes of one layout 3 turn: one presented picture for video.json, as in the
/// other pictures, however many areas the turn wrote; or one write error, the turn's first
/// failure, warned at the first failed turn and then every 300th. A turn that wrote nothing
/// counts nothing.
fn note_layout_turn(
    status: &DisplayStatus,
    writes: impl IntoIterator<Item = Result<()>>,
    failed_turns: &mut u64,
) {
    let mut wrote = false;
    let mut first_err = None;
    for w in writes {
        wrote = true;
        if let (Err(e), None) = (w, &first_err) {
            first_err = Some(e);
        }
    }
    if !wrote {
        return;
    }
    let result = first_err.map_or(Ok(()), Err);
    note_write(status, &result);
    if let Err(e) = result {
        *failed_turns += 1;
        if write_error_due(*failed_turns) {
            tracing::warn!(
                "preview: layout 3 cannot write the framebuffer (failed turns: {}): {}",
                failed_turns,
                e
            );
        }
    }
}

/// vstack#119: show layout 3, the local camera with autofocus's faces and panels over four strih
/// tiles, until the switch moves on (or on shutdown). Renders and feeds only with a monitor.
/// What reaches the screen: the camera band (the camera and both panels, whole rows) with each
/// camera picture, the tile row with each tile row, and the whole screen once a second, so
/// whatever the console draws on fb0 goes as it does in the other pictures.
#[allow(clippy::too_many_arguments)]
fn render_camera_info(
    display: &mut FramebufferDisplay,
    tap: &PreviewTap,
    running: &Arc<AtomicBool>,
    connector_present: &mut bool,
    logged_connector_state: &mut Option<bool>,
    status: &DisplayStatus,
    feed: &Feed,
    tile_feed: &mut Option<TileFeed>,
) {
    tracing::info!(
        "preview: showing layout 3, the LOCAL camera over Ableset, Camera info, PVW and PGM (double press, vstack#119)"
    );
    let (fb_w, fb_h) = display.dimensions();
    let mut screen = Screen::new(fb_w, fb_h, display.line_length() as usize);
    let (lay, stride) = (screen.lay, screen.stride);
    let mut af: Option<AutofocusFeed> = None;
    let mut frame = TapFrame::default();
    let mut panel_buf = Vec::new();
    let (mut camera_frames, mut tile_frames, mut failed_turns) = (0u64, 0u64, 0u64);
    let mut last_check = None::<Instant>;
    let mut last_report = Instant::now();
    while running.load(Ordering::Relaxed) && tap.switch().source() == PreviewSource::CameraAndInfo {
        if last_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            *connector_present = poll_connectors(status);
            status.note_phase(if *connector_present {
                DisplayPhase::CameraInfo
            } else {
                DisplayPhase::NoMonitor
            });
            log_connector_state(*connector_present, logged_connector_state);
            last_check = Some(Instant::now());
            match feed_change(*connector_present, af.is_some()) {
                FeedChange::Start => {
                    af = Some(AutofocusFeed::start());
                    if tile_feed.is_none() {
                        *tile_feed = TileFeed::start(feed, running, lay);
                    }
                    if let Some(t) = tile_feed.as_mut() {
                        // past the tile row of an earlier showing, which restart drops
                        t.tiles.take_newer(&mut t.seen, &mut screen.tiles);
                        t.want.store(true, Ordering::Relaxed);
                    }
                    screen.restart();
                }
                FeedChange::Stop => {
                    af = None;
                    if let Some(t) = tile_feed.as_ref() {
                        t.want.store(false, Ordering::Relaxed);
                    }
                }
                FeedChange::Keep => {}
            }
        }
        let Some(f) = af.as_mut() else {
            std::thread::sleep(Duration::from_millis(10));
            continue;
        };
        let camera = tap.take_newer(&mut frame);
        if camera {
            let picture = Picture {
                data: &frame.data,
                width: frame.width,
                height: frame.height,
                stride: frame.width * 2,
                fourcc: frame.fourcc,
            };
            let whole = Rect {
                x: 0,
                y: 0,
                w: frame.width,
                h: frame.height,
            };
            draw_scaled(&picture, whole, &mut screen.canvas, stride, lay.camera);
            let last = f.faces.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(faces) = fresh_faces(&last, Instant::now()) {
                draw_faces(faces, lay.camera, &mut screen.canvas, stride);
            }
            drop(last);
            camera_frames += 1;
        }
        let panels_new = f.panels.take_newer(&mut f.panels_seen, &mut panel_buf);
        if panels_new {
            draw_panels(&panel_buf, &lay, &mut screen.canvas, stride);
        }
        let tiles_new = match tile_feed.as_mut() {
            Some(t) => t.tiles.take_newer(&mut t.seen, &mut screen.tiles),
            None => false,
        };
        let puts = screen.turn(Instant::now(), camera, panels_new, tiles_new);
        // every planned area is written, also after a failed one
        let writes: Vec<Result<()>> = puts
            .iter()
            .map(|put| match *put {
                Put::Canvas(area) => display.write_rect(&screen.canvas, area),
                Put::Tiles => {
                    display.write_block(&screen.tiles, tile_row_stride(&lay), lay.tile_row)
                }
            })
            .collect();
        note_layout_turn(status, writes, &mut failed_turns);
        if tiles_new && puts.contains(&Put::Tiles) {
            tile_frames += 1;
        }
        if !(camera || panels_new || tiles_new) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if last_report.elapsed() >= Duration::from_secs(10) {
            let secs = last_report.elapsed().as_secs_f64();
            tracing::info!(
                "preview: layout 3 at {:.1} fps camera, {:.1} fps tiles",
                camera_frames as f64 / secs,
                tile_frames as f64 / secs
            );
            (camera_frames, tile_frames, last_report) = (0, 0, Instant::now());
        }
    }
    if let Some(t) = tile_feed.as_ref() {
        t.want.store(false, Ordering::Relaxed);
    }
    drop(af);
    tracing::info!("preview: layout 3 ends (vstack#119)");
}

/// Find and connect the preview's NDI source: the strih behind strih.lan, the preferred name, or
/// the one `STRIH-<box> (interkom)` output (#1362, issue 1431). `status` keeps video.json's
/// connectors current through the find window. The `last_*` arguments are the decisions logged
/// last, so each is logged once per change, never per retry. The search ends once `running` is
/// cleared (vstack#134) or the config wants another library (vstack#154).
fn connect_preview_receiver(
    feed: &Feed,
    running: &AtomicBool,
    status: Option<&DisplayStatus>,
    last_resolution: &mut Option<PreviewResolution>,
    last_strih_lan: &mut Option<Option<std::net::IpAddr>>,
) -> Result<NdiReceiver> {
    let library = library_to_receive(&feed.library);
    let config = &feed.config;
    let preferred = config.source_name.as_str();
    // issue 1431: re-resolve strih.lan on EVERY connect, so a changed router record moves the
    // preview with the intercom, the shading and the clock at the next reconnect.
    // issue 1569: only the default cameraman preview follows strih.lan; an explicit other
    // source (cam2's EVENT program monitor) is matched by its exact name alone.
    let follow = follows_strih_lan(preferred);
    let strih_ip = if follow { resolve_strih_lan() } else { None };
    if follow {
        if let Some(line) = strih_lan_log_line(last_strih_lan.as_ref(), strih_ip) {
            tracing::info!("{}", line);
            *last_strih_lan = Some(strih_ip);
        }
    }
    tracing::info!(
        "NDI display: connecting to preview source (preferred '{}') with {}...",
        preferred,
        library.name()
    );
    let search_label = format!(
        "the strih interkom output behind {STRIH_DNS_NAME}, {preferred} or the one \
         STRIH-<box> (interkom) output"
    );
    NdiReceiver::connect_while(
        config.find_timeout_secs,
        &search_label,
        RecvOptions {
            library: library.into(),
            ..RecvOptions::default()
        },
        || running.load(Ordering::Relaxed) && !feed.library.moves_on(),
        |sources, window_elapsed| {
            // vstack#106: video.json's connectors stay current through the find window (one
            // finder pass a second); the render gate is checked again once connected.
            if let Some(status) = status {
                poll_connectors(status);
            }
            let resolution = resolve_followed_preview_source(sources, preferred, strih_ip);
            let pick = pick_preview_source(&resolution, window_elapsed);
            // Log only a FINAL decision (a pick, or the end of the find window), and only
            // when it differs from the last one logged — never once per 1 s finder pass.
            if let Some(level) = preview_log_level(
                last_resolution.as_ref(),
                &resolution,
                pick.is_some(),
                window_elapsed,
            ) {
                let line = preview_log_line(&resolution, preferred);
                match level {
                    PreviewLogLevel::Info => tracing::info!("{}", line),
                    PreviewLogLevel::Warn => tracing::warn!("{}", line),
                }
                *last_resolution = Some(resolution);
            }
            pick
        },
    )
}

/// The library for the next search, loaded if it is new: a finder of it is made and ended.
fn library_to_receive(choice: &NdiLibraryChoice) -> Library {
    let before = choice.now();
    let library = choice.for_search(|l| NdiFinder::with_library(l.into()).map(drop));
    match choice.now() {
        now if now == before => {}
        (_, Some(why)) => tracing::warn!("NDI display: {why} (vstack#154)"),
        _ => tracing::info!("NDI display: now with {} (vstack#154)", library.name()),
    }
    library
}

/// Run the NDI display loop with automatic reconnection
/// This should be called from a low-priority thread
pub fn run_display_loop(
    config: NdiDisplayConfig,
    library: Arc<NdiLibraryChoice>,
    running: Arc<AtomicBool>,
    tap: Arc<PreviewTap>,
    status: Arc<DisplayStatus>,
) -> Result<()> {
    status.note_phase(DisplayPhase::WaitingForFramebuffer);
    tracing::info!(
        "NDI display starting, searching for source: {}",
        config.source_name
    );

    // Open framebuffer (retry indefinitely until display is connected)
    let mut display;
    let mut attempt = 0u32;
    loop {
        if !running.load(Ordering::Relaxed) {
            return Ok(());
        }
        attempt = attempt.saturating_add(1);
        match FramebufferDisplay::open(&config.fb_device) {
            Ok(d) => {
                tracing::info!("Framebuffer opened successfully");
                display = d;
                break;
            }
            Err(e) => {
                // vstack#106: video.json says whether a monitor is attached while /dev/fb0 is
                // missing (sysfs needs no framebuffer).
                poll_connectors(&status);
                // Log every 30 seconds (15 attempts * 2 seconds)
                if attempt % 15 == 1 {
                    tracing::warn!(
                        "Waiting for display (attempt {}): {} - will keep retrying...",
                        attempt,
                        e
                    );
                }
                sleep_while(&running, Duration::from_secs(2));
            }
        }
    }
    let (fb_width, fb_height) = display.dimensions();
    status.note_framebuffer(&config.fb_device, fb_width, fb_height);

    // #135/#244: connector presence + the last presence we LOGGED persist ACROSS reconnects.
    // Read + log the initial state ONCE here — so even a cam that never receives a frame (or whose
    // connect keeps failing) still emits the "no monitor — skipping render" diagnostic (#244). It
    // is re-polled on each (re)connect and inside the inner loop, but `log_connector_state` only
    // emits on an actual CHANGE, so a reconnect with an unchanged connector does NOT re-log — the
    // diagnostic is never spammed per reconnect (anti-flood, #130).
    // `None` (unknown sysfs layout) → render (never silently go dark).
    let mut connector_present = poll_connectors(&status);
    let mut logged_connector_state: Option<bool> = None;
    log_connector_state(connector_present, &mut logged_connector_state);

    // #1362: the last preview-source resolution LOGGED — persists across reconnects so the
    // "resolved to" / ambiguity line is logged once per change, not once per retry.
    let mut last_resolution: Option<PreviewResolution> = None;
    // issue 1431: the last strih.lan resolution LOGGED (same once-per-change rule).
    let mut last_strih_lan: Option<Option<std::net::IpAddr>> = None;

    // vstack#119: layout 3's tile thread, started at its first showing and kept for the loop.
    let mut tile_feed: Option<TileFeed> = None;
    let feed = Feed { config, library };

    // Outer reconnection loop - keeps trying to connect/reconnect
    while running.load(Ordering::Relaxed) {
        match tap.switch().source() {
            // Issue 1501: a double press put the local camera on the preview: no NDI receiver
            // meanwhile.
            PreviewSource::Local => {
                render_local_preview(
                    &mut display,
                    &tap,
                    &running,
                    &mut connector_present,
                    &mut logged_connector_state,
                    &status,
                );
                continue;
            }
            // vstack#119: layout 3 runs its own NDI receiver for the tiles.
            PreviewSource::CameraAndInfo => {
                render_camera_info(
                    &mut display,
                    &tap,
                    &running,
                    &mut connector_present,
                    &mut logged_connector_state,
                    &status,
                    &feed,
                    &mut tile_feed,
                );
                continue;
            }
            PreviewSource::Strih => {}
        }
        // #528: poll connector presence BEFORE connecting the NDI receiver — a monitor-less
        // cambox must not pull+decode the interkom NDI stream at all (previously this connected
        // unconditionally and only gated the *render*, wasting network/decode on every box
        // regardless of whether a monitor is attached). `None` (unknown sysfs layout) => treat
        // as present, same fail-safe as everywhere else in this function (never silently go dark).
        connector_present = poll_connectors(&status);
        log_connector_state(connector_present, &mut logged_connector_state);
        if !should_pull_ndi(connector_present) {
            status.note_phase(DisplayPhase::NoMonitor);
            // No monitor plugged in anywhere on this box — idle-poll cheaply instead of
            // connecting/pulling NDI. Picks up automatically the moment a monitor appears
            // (plugged in, or moved here from another cambox).
            std::thread::sleep(std::time::Duration::from_secs(1));
            continue;
        }

        // #1362: resolve the preview source from the LAN on EVERY (re)connect — the preferred
        // name when it is announced, else the ONE `STRIH-<box> (interkom)` output (after the
        // whole find window), never a pick between two strih boxes. A strih swap/rename is
        // therefore picked up on the next reconnect without a new binary.
        status.note_phase(DisplayPhase::Searching);
        let mut receiver = match connect_preview_receiver(
            &feed,
            &running,
            Some(&status),
            &mut last_resolution,
            &mut last_strih_lan,
        ) {
            Ok(r) => {
                status.note_receiving(r.source_name());
                tracing::info!(
                    "NDI display: connected to '{}' -> framebuffer {}x{}",
                    r.source_name(),
                    fb_width,
                    fb_height
                );
                r
            }
            Err(_) if !running.load(Ordering::Relaxed) => break,
            Err(_) if feed.library.moves_on() => continue,
            Err(e) => {
                tracing::warn!("Failed to connect to NDI source: {}, retrying in 5s...", e);
                sleep_while(&running, Duration::from_secs(5));
                continue;
            }
        };

        let mut frame_count: u64 = 0;
        let mut last_report = std::time::Instant::now();
        let mut no_frame_count: u64 = 0;
        let mut first_frame = true;
        // Frames delivered on THIS connection (does NOT reset with the 10s fps
        // window). #130: only escalate a no-frame gap to WARN once the receiver has
        // actually been feeding frames (a real stall); before that it's a benign
        // DEBUG ("source not delivering to this display" — normal on a cam with no
        // display feed, e.g. cam2 — which previously flooded the journal).
        let mut frames_this_connection: u64 = 0;
        // #135: connector-presence gate. When the DRM connector reports no monitor
        // (a disconnected/latched "phantom" fb after hot-unplug), SKIP rendering — the
        // fb still opens and writes fine, so this is the only signal that there is no
        // real monitor. Re-checked every ~1s inside the inner loop. Re-polled here on each
        // (re)connect (a monitor may have been (un)plugged during the gap); the shared
        // `logged_connector_state` (hoisted above the outer loop) means this only re-logs on
        // an actual change, never once per reconnect.
        connector_present = poll_connectors(&status);
        log_connector_state(connector_present, &mut logged_connector_state);

        // Inner display loop - runs until source disappears
        while running.load(Ordering::Relaxed) {
            if tap.switch().source() != PreviewSource::Strih {
                // Issue 1501: drop the receiver (like a monitor unplug); the outer loop renders
                // the local camera or layout 3 and reconnects when the switch comes back.
                break;
            }
            if feed.library.moves_on() {
                break;
            }
            // Capture frame with 100ms timeout
            match receiver.capture_frame(100) {
                Ok(Some(frame)) => {
                    no_frame_count = 0;
                    frames_this_connection += 1;

                    // #135: re-poll connector presence ~once/sec.
                    if frames_this_connection.is_multiple_of(CONNECTOR_RECHECK_FRAMES) {
                        connector_present = poll_connectors(&status);
                    }

                    // Debug: log fourcc on first frame
                    if first_frame {
                        let fourcc_bytes = frame.fourcc.to_le_bytes();
                        let fourcc_str = std::str::from_utf8(&fourcc_bytes).unwrap_or("????");
                        tracing::info!(
                            "NDI display: first frame fourcc={} (0x{:08x}), size={}x{}, data_len={}",
                            fourcc_str,
                            frame.fourcc,
                            frame.width,
                            frame.height,
                            frame.data.len()
                        );
                        first_frame = false;
                    }

                    // #135: only render when a monitor is actually connected. A
                    // disconnected connector with a latched/phantom fb would otherwise
                    // get a heavy software upscale to no real screen (the pre-event
                    // incident: 1080→4K → 99.9% CPU). When disconnected, skip the
                    // render+upscale entirely; capture/emit are unaffected.
                    // #244: re-log on a change (the initial state was already logged once
                    // before the inner loop).
                    log_connector_state(connector_present, &mut logged_connector_state);

                    if !should_pull_ndi(connector_present) {
                        // #528: the monitor went away mid-stream — DROP the receiver entirely
                        // (stop pulling/decoding NDI) instead of merely skipping the render. The
                        // outer loop's top-of-loop poll idle-polls until a monitor reappears.
                        tracing::info!(
                            "NDI display: monitor disconnected mid-stream — dropping receiver"
                        );
                        break;
                    }

                    // Display the frame (ignore errors - display may be disconnected)
                    let written =
                        display.display_frame(&frame.data, frame.width, frame.height, frame.fourcc);
                    note_write(&status, &written);
                    if let Err(e) = written {
                        // Only log occasionally to avoid spam
                        if frame_count.is_multiple_of(300) {
                            tracing::warn!("Display write failed (monitor disconnected?): {}", e);
                        }
                    }

                    frame_count += 1;

                    // Report fps every 10 seconds (less frequent than camera)
                    let elapsed = last_report.elapsed();
                    if elapsed.as_secs() >= 10 {
                        let fps = frame_count as f64 / elapsed.as_secs_f64();
                        tracing::info!(
                            "NDI display: {:.1} fps ({}x{} -> {}x{})",
                            fps,
                            frame.width,
                            frame.height,
                            fb_width,
                            fb_height
                        );
                        frame_count = 0;
                        last_report = std::time::Instant::now();
                    }
                }
                Ok(None) => {
                    // No frame available
                    no_frame_count += 1;
                    // vstack#106: keep video.json's connectors current while no frame comes
                    // (about once a second); the render gate itself is checked per frame above.
                    if no_frame_count.is_multiple_of(10) {
                        connector_present = poll_connectors(&status);
                    }

                    // After 10 seconds (100 * 100ms) with no frames, reconnect.
                    // #130: WARN only if frames had actually been flowing (a real
                    // stall); otherwise DEBUG — the source simply isn't feeding this
                    // display, normal on a monitor-less cam, and must not flood logs.
                    if no_frame_count >= 100 {
                        match no_frame_log_level(frames_this_connection) {
                            NoFrameLevel::Warn => tracing::warn!(
                                "NDI display: No frames for 10 seconds, reconnecting..."
                            ),
                            NoFrameLevel::Debug => tracing::debug!(
                                "NDI display: no frames for 10s (source not feeding), reconnecting..."
                            ),
                        }
                        break; // Exit inner loop to reconnect
                    }

                    if no_frame_count == 50 {
                        match no_frame_log_level(frames_this_connection) {
                            NoFrameLevel::Warn => {
                                tracing::warn!("NDI display: No frames received for 5 seconds")
                            }
                            NoFrameLevel::Debug => tracing::debug!(
                                "NDI display: no frames for 5s (source not feeding this display)"
                            ),
                        }
                    }
                }
                Err(e) => {
                    tracing::error!("NDI display: capture error: {}, reconnecting...", e);
                    break; // Exit inner loop to reconnect
                }
            }
        }

        // Receiver will be dropped here, then we retry connection in outer loop
        // vstack#106: nothing is received any more (stall, error, unplug or double press)
        status.note_phase(DisplayPhase::Searching);
        // vstack#119: a double press that left the interkom shows its picture at once
        let stays = tap.switch().source() == PreviewSource::Strih && !feed.library.moves_on();
        if running.load(Ordering::Relaxed) && stays {
            tracing::info!("NDI display: disconnected, will reconnect in 2s...");
            sleep_while(&running, Duration::from_secs(2));
        }
    }

    // the tiles' receiver goes with the loop (vstack#134)
    if let Some(t) = tile_feed {
        if t.thread.join().is_err() {
            tracing::error!("preview: the layout 3 tile thread had panicked");
        }
    }
    tracing::info!("NDI display stopped");
    Ok(())
}

/// Apply low-priority settings for the display thread
/// This ensures the display doesn't interfere with camera capture
pub fn apply_low_priority() {
    // Set nice value to lowest priority (19)
    unsafe {
        let result = libc::nice(19);
        if result != -1 {
            tracing::info!("NDI display: nice value set to 19 (lowest priority)");
        }
    }

    // #289 — keep the --display render OFF the isolated capture core (onto the
    // general cores) so the HDMI render path can never steal from the realtime grab.
    crate::affinity::pin_off_capture_core("NDI display");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ndi_display_config_default() {
        let config = NdiDisplayConfig::default();
        assert!(config.source_name.is_empty());
        assert_eq!(config.fb_device, "/dev/fb0");
        assert_eq!(config.find_timeout_secs, 30);
    }

    #[test]
    fn test_ndi_display_config_custom() {
        let config = NdiDisplayConfig {
            source_name: "STRIH-SNV (interkom)".to_string(),
            fb_device: "/dev/fb1".to_string(),
            find_timeout_secs: 60,
        };
        assert_eq!(config.source_name, "STRIH-SNV (interkom)");
        assert_eq!(config.fb_device, "/dev/fb1");
        assert_eq!(config.find_timeout_secs, 60);
    }

    #[test]
    fn only_the_default_preview_follows_strih_lan_1569() {
        assert!(follows_strih_lan(
            crate::preview_source::DEFAULT_PREVIEW_SOURCE
        ));
        assert!(!follows_strih_lan("STRIH-SNV (2ME PGM)"));
        assert!(!follows_strih_lan("STRIH-SNV (MULTIVIEW)"));
    }

    #[test]
    fn an_explicit_program_source_is_picked_by_name_beside_the_strih_lan_interkom_1569() {
        use crate::preview_source::{
            pick_preview_source, resolve_followed_preview_source, DiscoveredSource,
        };
        // the joint rig of 2.12.2026: strih.lan = strih-snv, which publishes both outputs
        let ip: std::net::IpAddr = "192.0.2.202".parse().unwrap();
        let sources = vec![
            DiscoveredSource {
                name: "STRIH-SNV (interkom)".to_string(),
                address: Some("192.0.2.202:5961".to_string()),
            },
            DiscoveredSource {
                name: "STRIH-SNV (2ME PGM)".to_string(),
                address: Some("192.0.2.202:5962".to_string()),
            },
        ];
        let program = "STRIH-SNV (2ME PGM)";
        // following strih.lan would show the interkom (the bug this guards against) ...
        let followed = resolve_followed_preview_source(&sources, program, Some(ip));
        assert_eq!(
            pick_preview_source(&followed, false).as_deref(),
            Some("STRIH-SNV (interkom)")
        );
        // ... so an explicit program source does not follow and gets the program on sight
        let strih_ip = if follows_strih_lan(program) {
            Some(ip)
        } else {
            None
        };
        let resolved = resolve_followed_preview_source(&sources, program, strih_ip);
        assert_eq!(
            pick_preview_source(&resolved, false).as_deref(),
            Some(program)
        );
    }

    #[test]
    fn should_pull_ndi_true_when_a_monitor_is_connected() {
        assert!(should_pull_ndi(true));
    }

    #[test]
    fn should_pull_ndi_false_when_no_monitor_is_connected() {
        // #528: a monitor-less cambox must neither CONNECT the NDI receiver (outer loop) nor
        // KEEP it connected mid-stream (inner loop) — the exact wasteful-pull gap #528's design
        // review flagged (previously the receiver connected unconditionally and only gated the
        // render, so a box with no monitor attached still pulled+decoded the interkom NDI stream
        // forever).
        assert!(!should_pull_ndi(false));
    }

    #[test]
    fn no_frame_gap_is_debug_when_never_received() {
        // #130: a display receiver that has NEVER delivered a frame on this connection
        // (cam2: the display NDI source isn't feeding it) must NOT escalate a no-frame
        // gap to WARN — that floods the journal during normal monitor-less operation.
        assert_eq!(no_frame_log_level(0), NoFrameLevel::Debug);
    }

    #[test]
    fn no_frame_gap_is_warn_after_a_real_stall() {
        // If frames WERE flowing and then stopped, that's a genuine total-stall signal
        // and stays a WARN — we must not suppress a real stall.
        assert_eq!(no_frame_log_level(1), NoFrameLevel::Warn);
        assert_eq!(no_frame_log_level(900), NoFrameLevel::Warn);
    }

    #[test]
    fn connector_log_due_on_initial_state_even_without_a_frame() {
        // #244: the whole point — the initial connector state (connected OR disconnected)
        // is "due" the first time it is observed (last_logged == None), so the diagnostic
        // is emitted before the inner frame loop. A monitor-less cam whose NDI source never
        // delivers a frame therefore still logs "no monitor — skipping render".
        assert!(
            connector_log_due(false, None),
            "initial disconnected state must log (the zero-frame phantom-fb case #244)"
        );
        assert!(
            connector_log_due(true, None),
            "initial connected state must also log once"
        );
    }

    #[test]
    fn connector_log_due_only_on_change_thereafter() {
        // An unchanged state is NOT re-logged (no log flood, #130) — only a transition is.
        assert!(
            !connector_log_due(false, Some(false)),
            "unchanged disconnected state must NOT re-log"
        );
        assert!(
            !connector_log_due(true, Some(true)),
            "unchanged connected state must NOT re-log"
        );
        assert!(
            connector_log_due(true, Some(false)),
            "a disconnected→connected transition must log"
        );
        assert!(
            connector_log_due(false, Some(true)),
            "a connected→disconnected transition must log"
        );
    }

    #[test]
    fn test_ndi_display_config_fields() {
        let config = NdiDisplayConfig {
            source_name: "test".to_string(),
            fb_device: "/dev/fb0".to_string(),
            find_timeout_secs: 10,
        };
        // Verify all fields are accessible
        assert!(!config.source_name.is_empty());
        assert!(!config.fb_device.is_empty());
        assert!(config.find_timeout_secs > 0);
    }
    /// vstack#119: layout 3's tiles are the interkom's quadrants, also on a box whose preview
    /// shows another source; the rest of the settings stay the box's.
    #[test]
    fn layout_3_tiles_come_from_the_interkom_whatever_the_preview_shows() {
        let cam2 = NdiDisplayConfig {
            source_name: "STRIH-SNV (2ME PGM)".to_string(),
            fb_device: "/dev/fb1".to_string(),
            find_timeout_secs: 12,
        };
        let tiles = tile_feed_config(&cam2);
        assert_eq!(tiles.source_name, "STRIH-SNV (interkom)");
        assert!(follows_strih_lan(&tiles.source_name));
        assert_eq!(
            (tiles.fb_device.as_str(), tiles.find_timeout_secs),
            ("/dev/fb1", 12)
        );
        assert_eq!(cam2.source_name, "STRIH-SNV (2ME PGM)");
    }

    /// A library in place of NDI's: one source, "TEST (monitor)", whose pictures are all `grey`.
    fn stand_in(folder: &std::path::Path, file: &str, grey: u8) {
        let mut code = format!(
            r#"
            #include <string.h>
            #include <stdint.h>
            #include <unistd.h>
            typedef struct {{ const char *name, *url; }} source;
            typedef struct {{
                int width, height; uint32_t fourcc; int rate_n, rate_d; float aspect; int format;
                int64_t timecode; uint8_t *data; int stride; const char *metadata; int64_t time;
            }} picture;
            static source SOURCE = {{ "TEST (monitor)", 0 }};
            static uint8_t DATA[64 * 36 * 4];
            const source *NDIlib_find_get_current_sources(void *f, uint32_t *n) {{ *n = 1; return &SOURCE; }}
            int NDIlib_recv_capture_v3(void *r, picture *p, void *a, void *m, uint32_t ms) {{
                usleep(5000);
                memset(p, 0, sizeof *p);
                memset(DATA, {grey}, sizeof DATA);
                p->width = 64; p->height = 36; p->stride = 64 * 4; p->data = DATA;
                memcpy(&p->fourcc, "BGRX", 4);
                p->rate_n = 30; p->rate_d = 1; p->format = 1;
                return 1;
            }}
            "#
        );
        for name in [
            "initialize",
            "destroy",
            "send_create",
            "send_destroy",
            "send_send_video_v2",
            "send_send_video_async_v2",
            "send_send_audio_v3",
            "send_get_no_connections",
            "find_create_v2",
            "find_destroy",
            "find_wait_for_sources",
            "recv_create_v3",
            "recv_destroy",
            "recv_free_video_v2",
            "recv_free_audio_v3",
            "recv_send_metadata",
            "recv_get_performance",
        ] {
            code += &format!("long NDIlib_{name}(void) {{ return 1; }}\n");
        }
        let source = folder.join(file).with_extension("c");
        std::fs::write(&source, code).unwrap();
        let made = std::process::Command::new("cc")
            .args(["-w", "-shared", "-fPIC", "-o"])
            .args([&folder.join(file), &source])
            .status();
        assert!(made.expect("cc, which cargo needs too").success());
    }

    /// vstack#154: the receiver of the tiles goes over to the library that is set, while it runs.
    #[test]
    fn the_tiles_are_received_with_the_library_that_is_set() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["NDI_RUNTIME_DIR_V6", "NSTACK_DIR"] {
            std::env::set_var(name, dir.path());
        }
        stand_in(dir.path(), "libndi.so.6", 40);
        let feed = Feed {
            config: NdiDisplayConfig {
                source_name: "TEST (monitor)".to_string(),
                ..NdiDisplayConfig::default()
            },
            library: Arc::new(NdiLibraryChoice::new(
                "test",
                Library::Sdk,
                dir.path().join("mark"),
            )),
        };
        let lay = preview_layout::layout(1920, 1080);
        let stride = tile_row_stride(&lay);
        let (running, want) = (AtomicBool::new(true), AtomicBool::new(true));
        let tiles = Mailbox::default();
        // the brightest blue of the tiles, once it is this one
        let shows = |grey: u8| {
            let (begun, mut seen, mut row) = (Instant::now(), 0, Vec::new());
            let mut brightest = None;
            // not one from before
            tiles.take_newer(&mut seen, &mut row);
            while brightest != Some(grey) {
                assert!(
                    begun.elapsed() < Duration::from_secs(20),
                    "{brightest:?} instead of {grey}"
                );
                std::thread::sleep(Duration::from_millis(10));
                if tiles.take_newer(&mut seen, &mut row) {
                    brightest = row.iter().step_by(4).copied().max();
                }
            }
        };
        std::thread::scope(|s| {
            s.spawn(|| run_tile_feed(&feed, &running, &want, &tiles, lay, stride));
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                shows(40);
                // its file is not there: the old one goes on
                feed.library.want(Library::Nstack);
                while feed.library.now().1.is_none() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                shows(40);
                assert_eq!(feed.library.now().0, Some(Library::Sdk));
                stand_in(dir.path(), "libnstack.so", 200);
                feed.library.want(Library::Nstack);
                shows(200);
                assert_eq!(feed.library.now(), (Some(Library::Nstack), None));
                feed.library.want(Library::Sdk);
                shows(40);
            }));
            running.store(false, Ordering::Relaxed);
            done.unwrap();
        });
    }

    /// vstack#119: video.json reads layout 3 like the other pictures: a turn that wrote is one
    /// presented picture however many areas it wrote, a failed one is one write error with its
    /// first failure, and a turn that wrote nothing counts nothing.
    #[test]
    fn a_layout_3_turn_counts_once_for_video_json() {
        let status = DisplayStatus::following(crate::preview_tap::PreviewSwitch::new());
        let read = |s: &DisplayStatus| {
            let s = s.snapshot(Instant::now());
            let drawing = s.drawing();
            (s.frames_presented, s.write_errors, s.last_error, drawing)
        };
        let mut failed = 0;
        note_layout_turn(&status, [], &mut failed);
        assert_eq!((read(&status), failed), ((0, 0, None, false), 0));
        note_layout_turn(&status, [Ok(()), Ok(()), Ok(())], &mut failed);
        assert_eq!((read(&status), failed), ((1, 0, None, true), 0));
        let turn = [
            Ok(()),
            Err(anyhow::anyhow!("fb0 gone")),
            Err(anyhow::anyhow!("later")),
        ];
        note_layout_turn(&status, turn, &mut failed);
        let (presented, errors, last, _) = read(&status);
        assert_eq!((presented, errors, failed), (1, 1, 1));
        assert!(
            last.is_some_and(|e| e.contains("fb0 gone")),
            "the first failure"
        );
        note_layout_turn(&status, [Err(anyhow::anyhow!("again"))], &mut failed);
        assert_eq!((read(&status).1, failed), (2, 2));
    }
}
