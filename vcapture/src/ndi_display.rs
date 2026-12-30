//! NDI Display - receives NDI stream and displays on local HDMI output
//!
//! This module provides a simple NDI receiver that displays video on the local
//! framebuffer. Designed to run at low priority to not interfere with the
//! camera capture/send pipeline.
//!
//! All of it runs also without a monitor, into memory: the load of a camera is the same whether its
//! monitor is on or not (vstack#207, owner 30.12.2026). Before, #135 and #528 stopped it there.

use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::capture_power::{sleep_as_long_as, sleep_while};
use crate::display_status::{DisplayPhase, DisplayStatus};
use crate::ndi::{NdiFinder, ReceivedFrame, RecvColor, RecvOptions};
use crate::ndi_library_choice::{NdiLibraryChoice, Receiver};
use crate::operator_screen::OperatorScreen;
use crate::preview_layout::{
    draw_faces, draw_panels, draw_scaled, draw_tiles, faces_log_line, fetch_faces, fetch_panels,
    fresh_faces, panels_log_line, tile_row_stride, tile_wait, write_error_due, Faces, Layout,
    Mailbox, PanelPoll, PanelUpdate, Part, Picture, Rect, Screen, AUTOFOCUS_ADDR, FACES_EVERY,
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

/// The time between two looks at the monitors.
const LOOK_EVERY: Duration = Duration::from_secs(1);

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

/// What the preview's receivers go by: where the picture comes from, and whether the library can be used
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
/// (the source simply isn't feeding this display).
pub fn no_frame_log_level(frames_received_on_connection: u64) -> NoFrameLevel {
    if frames_received_on_connection > 0 {
        NoFrameLevel::Warn
    } else {
        NoFrameLevel::Debug
    }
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

/// The cameraman's monitor, and what video.json says of it (vstack#106).
struct Preview<'a> {
    screen: OperatorScreen,
    status: &'a DisplayStatus,
    /// The framebuffer device.
    device: &'a str,
    /// The kernel's list of connectors.
    connectors: &'a str,
    looked: Option<Instant>,
    failed: u64,
}

impl<'a> Preview<'a> {
    fn new(device: &'a str, connectors: &'a str, status: &'a DisplayStatus) -> Self {
        Self {
            screen: OperatorScreen::new(device),
            status,
            device,
            connectors,
            looked: None,
            failed: 0,
        }
    }

    /// Look at the monitors, once every [`LOOK_EVERY`]: one that came or went is where the next
    /// picture goes or not. The size of the picture can change with it.
    fn look(&mut self, now: Instant) {
        if self.looked.is_some_and(|t| now < t + LOOK_EVERY) {
            return;
        }
        self.looked = Some(now);
        let monitors = self.screen.look_at_monitors(self.connectors);
        self.status.note_connectors(monitors);
        self.status.note_presenter(self.screen.presenter());
        if let Some((w, h)) = self.screen.framebuffer() {
            self.status.note_framebuffer(self.device, w, h);
        }
    }

    /// One picture, on the monitor or in memory.
    fn show(&mut self, parts: &[Part]) {
        let shown = self.screen.show(parts, Instant::now());
        self.note(shown);
    }

    /// One picture noted: presented, or an error, warned of at the first and then every 300th.
    fn note(&mut self, shown: Result<()>) {
        self.status.note_presenter(self.screen.presenter());
        let Err(e) = shown else {
            self.status.note_presented(Instant::now());
            return;
        };
        self.status.note_write_error(&e.to_string(), Instant::now());
        self.failed += 1;
        if write_error_due(self.failed) {
            tracing::warn!(
                "preview: a picture was not shown ({} so far): {e:#}",
                self.failed
            );
        }
    }
}

/// Issue 1501: show the local camera from `tap` while its switch says local. Returns when the
/// switch moves on (or on shutdown). Sleeps 10 ms when the tap holds no newer frame.
fn render_local_preview(preview: &mut Preview, tap: &PreviewTap, running: &AtomicBool) {
    tracing::info!("preview: showing the LOCAL camera (double press, issue 1501)");
    preview.status.note_phase(DisplayPhase::Local);
    let mut frame = TapFrame::default();
    let mut shown: u64 = 0;
    while running.load(Ordering::Relaxed) && tap.switch().source() == PreviewSource::Local {
        preview.look(Instant::now());
        if !tap.take_newer(&mut frame) {
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }
        let picture = preview
            .screen
            .whole(&frame.data, frame.width, frame.height, frame.fourcc);
        preview.show(&picture.parts());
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

/// vstack#119: layout 3's strih tiles. One thread for the whole display loop, so a press during an
/// NDI search (a find window of up to 30 s cannot be cut short) never stacks receivers. It holds a
/// receiver only while `want` is set.
struct TileFeed {
    thread: std::thread::JoinHandle<()>,
    /// The layout to cut the tiles for.
    want: Arc<Mutex<Option<Layout>>>,
    /// The newest tile row, [`tile_row_stride`] bytes per row (the layout's width, not the
    /// screen's).
    tiles: Arc<Mailbox>,
    seen: u64,
}

impl TileFeed {
    /// Spawned from the display thread, so it keeps its nice 19 and its cores off the capture
    /// core. None when no thread can be had (logged); the next showing of layout 3 tries again.
    fn start(feed: &Feed, running: &Arc<AtomicBool>) -> Option<Self> {
        let want = Arc::new(Mutex::new(None));
        let tiles = Arc::new(Mailbox::default());
        let feed = Feed {
            config: tile_feed_config(&feed.config),
            library: Arc::clone(&feed.library),
        };
        let (w, t, r) = (Arc::clone(&want), Arc::clone(&tiles), Arc::clone(running));
        let thread = std::thread::Builder::new()
            .name("preview-tiles".into())
            .spawn(move || run_tile_feed(&feed, &r, &w, &t))
            .map_err(|e| tracing::warn!("preview: layout 3 shows no strih tiles, no thread: {}", e))
            .ok()?;
        Some(Self {
            thread,
            want,
            tiles,
            seen: 0,
        })
    }

    fn want(&self, lay: Option<Layout>) {
        *self.want.lock().unwrap_or_else(|p| p.into_inner()) = lay;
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
/// is set, until `running` ends. Without `want` it holds no receiver.
fn run_tile_feed(feed: &Feed, running: &AtomicBool, want: &Mutex<Option<Layout>>, tiles: &Mailbox) {
    let (mut last_resolution, mut last_strih_lan) = (None, None);
    let mut row = Vec::new();
    let layout = || {
        let lay = *want.lock().unwrap_or_else(|p| p.into_inner());
        lay.filter(|_| running.load(Ordering::Relaxed))
    };
    let wanted = || layout().is_some();
    while running.load(Ordering::Relaxed) {
        if !wanted() {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        // the pictures as they are decoded: no conversion of the whole picture (vstack#205)
        let mut receiver = match connect_preview_receiver(
            feed,
            RecvColor::UyvyBgra,
            running,
            None,
            &mut last_resolution,
            &mut last_strih_lan,
        ) {
            Ok(r) => r,
            Err(_) if !running.load(Ordering::Relaxed) => break,
            Err(e) => {
                // what is wrong with the library is in the log already
                if feed.library.problem().is_none() {
                    tracing::warn!("preview: layout 3 tiles: {}, retrying in 5 s", e);
                }
                sleep_as_long_as(wanted, Duration::from_secs(5));
                continue;
            }
        };
        tracing::info!(
            "preview: layout 3 tiles from '{}' (vstack#119)",
            receiver.source_name()
        );
        // the picture there is, and nothing decoded that is not taken
        let mut pictures = match receiver.0.ndi.frame_sync() {
            Ok(pictures) => pictures,
            Err(e) => {
                tracing::warn!("preview: layout 3 tiles: {}, retrying in 5 s", e);
                sleep_as_long_as(wanted, Duration::from_secs(5));
                continue;
            }
        };
        let (mut last_new, mut last_look) = (Instant::now(), None);
        while let Some(lay) = layout() {
            std::thread::sleep(tile_wait(last_look, Instant::now()));
            last_look = Some(Instant::now());
            let stride = tile_row_stride(&lay);
            let bytes = stride * lay.tile_row.h as usize;
            // a new buffer, or one of another layout
            if row.len() != bytes {
                row.clear();
                row.resize(bytes, 0);
            }
            let drawn = pictures.look(|v| {
                let picture = Picture {
                    data: v.data(),
                    width: v.width(),
                    height: v.height(),
                    stride: v.stride(),
                    fourcc: v.fourcc(),
                };
                draw_tiles(&picture, &lay, &mut row, stride);
            });
            receiver.0.goes_on(drawn.is_some());
            if drawn.is_some() {
                tiles.put(&mut row);
                last_new = Instant::now();
            } else if last_new.elapsed() >= Duration::from_secs(10) {
                tracing::warn!("preview: layout 3 tiles: no frame for 10 s, reconnecting");
                break;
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

/// Layout 3 on a monitor of `size`, for the tiles' thread too.
fn lay_out(size: (u32, u32), tile_feed: &Option<TileFeed>) -> Screen {
    let screen = Screen::new(size.0, size.1);
    if let Some(t) = tile_feed {
        t.want(Some(screen.lay));
    }
    screen
}

/// vstack#119: show layout 3, the local camera with autofocus's faces and panels over four strih
/// tiles, until the switch moves on (or on shutdown). Each camera picture shows the whole screen,
/// with the newest tiles and panels ([`Screen::turn`]).
fn render_camera_info(
    preview: &mut Preview,
    tap: &PreviewTap,
    running: &Arc<AtomicBool>,
    feed: &Feed,
    tile_feed: &mut Option<TileFeed>,
) {
    tracing::info!(
        "preview: showing layout 3, the LOCAL camera over Ableset, Camera info, PVW and PGM (double press, vstack#119)"
    );
    preview.status.note_phase(DisplayPhase::CameraInfo);
    if tile_feed.is_none() {
        *tile_feed = TileFeed::start(feed, running);
    }
    if let Some(t) = tile_feed.as_mut() {
        // past the tile row of an earlier showing
        t.tiles.take_newer(&mut t.seen, &mut Vec::new());
    }
    let mut af = AutofocusFeed::start();
    let mut size = preview.screen.dimensions();
    let mut screen = lay_out(size, tile_feed);
    let mut frame = TapFrame::default();
    let mut panel_buf = Vec::new();
    let (mut camera_frames, mut tile_frames) = (0u64, 0u64);
    let mut last_report = Instant::now();
    while running.load(Ordering::Relaxed) && tap.switch().source() == PreviewSource::CameraAndInfo {
        preview.look(Instant::now());
        // a monitor of another size
        let laid_anew = size != preview.screen.dimensions();
        if laid_anew {
            size = preview.screen.dimensions();
            screen = lay_out(size, tile_feed);
        }
        let (lay, stride) = (screen.lay, screen.stride);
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
            let last = af.faces.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(faces) = fresh_faces(&last, Instant::now()) {
                draw_faces(faces, lay.camera, &mut screen.canvas, stride);
            }
            drop(last);
            camera_frames += 1;
        }
        let panels_new = af.panels.take_newer(&mut af.panels_seen, &mut panel_buf);
        if panels_new || laid_anew {
            draw_panels(&panel_buf, &lay, &mut screen.canvas, stride);
        }
        let tiles_new = match tile_feed.as_mut() {
            Some(t) => t.tiles.take_newer(&mut t.seen, &mut screen.tiles),
            None => false,
        };
        if screen.turn(Instant::now(), camera, panels_new || tiles_new) {
            match screen.parts() {
                Ok(parts) => preview.show(&parts),
                Err(e) => preview.note(Err(e.into())),
            }
        }
        if tiles_new && screen.whole_tiles() {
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
        t.want(None);
    }
    tracing::info!("preview: layout 3 ends (vstack#119)");
}

/// Find and connect the preview's NDI source: the strih behind strih.lan, the preferred name, or
/// the one `STRIH-<box> (interkom)` output (#1362, issue 1431). `preview` keeps looking at its
/// monitors through the find window. The `last_*` arguments are the decisions logged last, so each
/// is logged once per change, never per retry. The search ends once `running` is cleared
/// (vstack#134).
fn connect_preview_receiver<'a>(
    feed: &'a Feed,
    color: RecvColor,
    running: &AtomicBool,
    mut preview: Option<&mut Preview>,
    last_resolution: &mut Option<PreviewResolution>,
    last_strih_lan: &mut Option<Option<std::net::IpAddr>>,
) -> Result<PreviewReceiver<'a>> {
    let Feed {
        config,
        library: choice,
    } = feed;
    let library = choice.for_search(|l| NdiFinder::with_library(l).map(drop));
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
    // what is wrong with the library is in the log already
    if choice.problem().is_none() {
        tracing::info!(
            "NDI display: connecting to preview source (preferred '{}') with {}...",
            preferred,
            library.name()
        );
    }
    let search_label = format!(
        "the strih interkom output behind {STRIH_DNS_NAME}, {preferred} or the one \
         STRIH-<box> (interkom) output"
    );
    let receiver = choice.connect(
        config.find_timeout_secs,
        &search_label,
        RecvOptions {
            color,
            library,
            ..RecvOptions::default()
        },
        || running.load(Ordering::Relaxed),
        |sources, window_elapsed| {
            // one finder pass a second
            if let Some(p) = preview.as_deref_mut() {
                p.look(Instant::now());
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
    )?;
    Ok(PreviewReceiver(receiver))
}

/// A receiver of the preview.
struct PreviewReceiver<'a>(Receiver<'a>);

impl PreviewReceiver<'_> {
    fn source_name(&self) -> &str {
        self.0.ndi.source_name()
    }

    fn frame(&mut self, timeout_ms: u32) -> Result<Option<ReceivedFrame>> {
        let got = self.0.ndi.capture_frame(timeout_ms)?;
        self.0.goes_on(got.is_some());
        Ok(got)
    }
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
    tracing::info!(
        "NDI display starting, searching for source: {}",
        config.source_name
    );
    let device = config.fb_device.clone();
    let preview = Preview::new(&device, DRM_CLASS_DIR, &status);
    run_preview(preview, Feed { config, library }, &running, &tap);
    tracing::info!("NDI display stopped");
    Ok(())
}

/// The pictures the switch asks for, on `preview`, until `running` ends.
fn run_preview(mut preview: Preview, feed: Feed, running: &Arc<AtomicBool>, tap: &PreviewTap) {
    let status = preview.status;
    // #1362: the last preview-source resolution LOGGED — persists across reconnects so the
    // "resolved to" / ambiguity line is logged once per change, not once per retry.
    let mut last_resolution: Option<PreviewResolution> = None;
    // issue 1431: the last strih.lan resolution LOGGED (same once-per-change rule).
    let mut last_strih_lan: Option<Option<std::net::IpAddr>> = None;

    // vstack#119: layout 3's tile thread, started at its first showing and kept for the loop.
    let mut tile_feed: Option<TileFeed> = None;

    // Outer reconnection loop - keeps trying to connect/reconnect
    while running.load(Ordering::Relaxed) {
        match tap.switch().source() {
            // Issue 1501: a double press put the local camera on the preview: no NDI receiver
            // meanwhile.
            PreviewSource::Local => {
                render_local_preview(&mut preview, tap, running);
                continue;
            }
            // vstack#119: layout 3 runs its own NDI receiver for the tiles.
            PreviewSource::CameraAndInfo => {
                render_camera_info(&mut preview, tap, running, &feed, &mut tile_feed);
                continue;
            }
            PreviewSource::Strih => {}
        }
        // also while there is no library to search with, or no picture comes
        preview.look(Instant::now());
        // #1362: resolve the preview source from the LAN on EVERY (re)connect — the preferred
        // name when it is announced, else the ONE `STRIH-<box> (interkom)` output (after the
        // whole find window), never a pick between two strih boxes. A strih swap/rename is
        // therefore picked up on the next reconnect without a new binary.
        status.note_phase(DisplayPhase::Searching);
        let mut receiver = match connect_preview_receiver(
            &feed,
            RecvColor::default(),
            running,
            Some(&mut preview),
            &mut last_resolution,
            &mut last_strih_lan,
        ) {
            Ok(r) => {
                status.note_receiving(r.source_name());
                let (w, h) = preview.screen.dimensions();
                tracing::info!("NDI display: connected to '{}' -> {w}x{h}", r.source_name());
                r
            }
            Err(_) if !running.load(Ordering::Relaxed) => break,
            Err(e) => {
                // what is wrong with the library is in the log already
                if feed.library.problem().is_none() {
                    tracing::warn!("Failed to connect to NDI source: {}, retrying in 5s...", e);
                }
                // a double press for another layout is not kept waiting
                let strih = || tap.switch().source() == PreviewSource::Strih;
                let wanted = || running.load(Ordering::Relaxed) && strih();
                sleep_as_long_as(wanted, Duration::from_secs(5));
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
        // DEBUG ("source not delivering to this display", which previously flooded the
        // journal of cam2).
        let mut frames_this_connection: u64 = 0;
        // Inner display loop - runs until source disappears
        while running.load(Ordering::Relaxed) {
            if tap.switch().source() != PreviewSource::Strih {
                // Issue 1501: drop the receiver; the outer loop renders
                // the local camera or layout 3 and reconnects when the switch comes back.
                break;
            }
            preview.look(Instant::now());
            // Capture frame with 100ms timeout
            match receiver.frame(100) {
                Ok(Some(frame)) => {
                    no_frame_count = 0;
                    frames_this_connection += 1;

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

                    let picture =
                        preview
                            .screen
                            .whole(&frame.data, frame.width, frame.height, frame.fourcc);
                    preview.show(&picture.parts());

                    frame_count += 1;

                    // Report fps every 10 seconds (less frequent than camera)
                    let elapsed = last_report.elapsed();
                    if elapsed.as_secs() >= 10 {
                        let fps = frame_count as f64 / elapsed.as_secs_f64();
                        let (w, h) = preview.screen.dimensions();
                        tracing::info!(
                            "NDI display: {:.1} fps ({}x{} -> {w}x{h})",
                            fps,
                            frame.width,
                            frame.height
                        );
                        frame_count = 0;
                        last_report = std::time::Instant::now();
                    }
                }
                Ok(None) => {
                    // No frame available
                    no_frame_count += 1;
                    // After 10 seconds (100 * 100ms) with no frames, reconnect.
                    // #130: WARN only if frames had actually been flowing (a real
                    // stall); otherwise DEBUG — the source simply isn't feeding this
                    // display, and must not flood logs.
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
        // vstack#106: nothing is received any more (stall, error or double press)
        status.note_phase(DisplayPhase::Searching);
        // vstack#119: a double press that left the interkom shows its picture at once
        let stays = tap.switch().source() == PreviewSource::Strih;
        if running.load(Ordering::Relaxed) && stays {
            tracing::info!("NDI display: disconnected, will reconnect in 2s...");
            sleep_while(running, Duration::from_secs(2));
        }
    }

    // the tiles' receiver goes with the loop (vstack#134)
    if let Some(t) = tile_feed {
        if t.thread.join().is_err() {
            tracing::error!("preview: the layout 3 tile thread had panicked");
        }
    }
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
    use crate::display_status::ShownBy;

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
    fn no_frame_gap_is_debug_when_never_received() {
        // #130: a display receiver that has NEVER delivered a frame on this connection
        // (cam2: the display NDI source isn't feeding it) must NOT escalate a no-frame
        // gap to WARN — that floods the journal.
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

    /// The kernel's list with one connector.
    fn connector(status: &str, enabled: &str) -> tempfile::TempDir {
        let drm = tempfile::tempdir().unwrap();
        plug(&drm, status, enabled);
        drm
    }

    fn plug(drm: &tempfile::TempDir, status: &str, enabled: &str) {
        let dir = drm.path().join("card0-HDMI-A-1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("status"), status).unwrap();
        std::fs::write(dir.join("enabled"), enabled).unwrap();
    }

    /// vstack#207: a box without a monitor does the whole work, and video.json tells it from a
    /// monitor and from a fault. There is no framebuffer before the first monitor (cam1, cam4).
    #[test]
    fn video_json_tells_no_monitor_from_a_monitor_the_picture_does_not_reach() {
        let status = DisplayStatus::default();
        let drm = connector("disconnected", "disabled");
        let mut preview = Preview::new("/no/such/fb", drm.path().to_str().unwrap(), &status);
        let (w, h) = preview.screen.dimensions();
        assert_eq!((w, h), (1920, 1080));
        let picture = [Part::Black(Rect { x: 0, y: 0, w, h })];
        let t0 = Instant::now();
        preview.look(t0);
        preview.show(&picture);
        let read = || status.snapshot(Instant::now());
        let s = read();
        assert_eq!((s.connected(), s.drawing()), (false, true));
        assert_eq!(
            (s.presenter, s.framebuffer.clone()),
            (Some(ShownBy::Memory), None)
        );
        assert_eq!((s.frames_presented, s.write_errors), (1, 0));
        // looked at once a second
        plug(&drm, "connected", "enabled");
        preview.look(t0 + Duration::from_millis(999));
        assert!(!read().connected());
        preview.look(t0 + Duration::from_secs(1));
        assert!(read().connected());
        for errors in 1..=2 {
            preview.show(&picture);
            let s = read();
            assert_eq!((s.presenter, s.frames_presented), (None, 1));
            assert_eq!((s.write_errors, preview.failed), (errors, errors));
            let why = s.last_error.unwrap();
            assert!(
                why.contains("card0-HDMI-A-1") && why.contains("/no/such/fb"),
                "{why}"
            );
        }
    }

    /// A monitor whose card is refused: video.json has its framebuffer and what shows the picture.
    #[test]
    fn video_json_has_the_framebuffer_of_the_monitor_that_is_there() {
        let status = DisplayStatus::default();
        let drm = connector("connected", "enabled");
        let open = || {
            let file = tempfile::tempfile()?;
            Ok(crate::display::FramebufferDisplay::over(file, 2, 2, 8))
        };
        let mut preview = Preview {
            screen: OperatorScreen::with_card(
                Box::new(open),
                Box::new(|_| anyhow::bail!("another program has it")),
            ),
            ..Preview::new("/dev/fb7", drm.path().to_str().unwrap(), &status)
        };
        preview.look(Instant::now());
        preview.show(&[Part::Black(Rect {
            x: 0,
            y: 0,
            w: 2,
            h: 2,
        })]);
        let s = status.snapshot(Instant::now());
        assert_eq!((s.connected(), s.drawing()), (true, true));
        assert_eq!(s.presenter, Some(ShownBy::Fbdev));
        let fb = s.framebuffer.unwrap();
        assert_eq!(
            (fb.device.as_str(), fb.width, fb.height),
            ("/dev/fb7", 2, 2)
        );
    }
}

#[cfg(test)]
#[path = "ndi_display_library_tests.rs"]
mod library_tests;
