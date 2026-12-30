//! vstack#106: the cameraman HDMI preview's state, served as video.json's `display` object, so
//! dcontroller's rig readiness check (dcontroller#294) can read "the cameraman screen is on and
//! showing" for each camera.
//!
//! The display thread (`ndi_display::run_display_loop`) notes what it does: the phase it is in,
//! the framebuffer it opened, the connected DRM connectors, the source it shows, each frame it
//! presented and each failed write. The HTTP thread reads a [`DisplaySnapshot`]. A frame
//! presented within [`DRAWING_WITHIN`] counts as drawing: on and showing = `connected` and
//! `drawing`. Without a monitor the picture is drawn all the same, `drawing` with `presenter`
//! `memory` (vstack#207). With `kms` the picture is on the monitor whole (vstack#178). With `fbdev`
//! `drawing` means the framebuffer write succeeded; it cannot see a screen another DRM master took
//! over or a blanked console. Pure std, no I/O.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// A frame presented within this long counts as drawing. The preview shows 30-60 fps, and the
/// display thread reconnects after 10 s without frames.
pub const DRAWING_WITHIN: Duration = Duration::from_secs(2);

/// Where the display thread is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayPhase {
    /// Looking for the NDI preview source (or connecting to it).
    Searching,
    /// Receiving the NDI preview source.
    Receiving,
    /// Showing the local camera (the power button's double press, issue 1501).
    Local,
    /// Showing layout 3: the local camera over four strih tiles (vstack#119).
    CameraInfo,
}

impl DisplayPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            DisplayPhase::Searching => "searching",
            DisplayPhase::Receiving => "receiving",
            DisplayPhase::Local => "local",
            DisplayPhase::CameraInfo => "camera_info",
        }
    }
}

/// What has the picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShownBy {
    /// The monitor, through the graphics card's two pages: whole pictures (vstack#178).
    Kms,
    /// The monitor, through the framebuffer it reads, where the picture can tear.
    Fbdev,
    /// Nobody: no monitor is there, the picture is drawn into memory (vstack#207).
    Memory,
}

impl ShownBy {
    pub fn as_str(self) -> &'static str {
        match self {
            ShownBy::Kms => "kms",
            ShownBy::Fbdev => "fbdev",
            ShownBy::Memory => "memory",
        }
    }
}

/// The framebuffer the preview draws into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Framebuffer {
    pub device: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Default)]
struct Inner {
    phase: Option<DisplayPhase>,
    framebuffer: Option<Framebuffer>,
    presenter: Option<ShownBy>,
    connectors: Option<Vec<String>>,
    source: Option<String>,
    last_presented: Option<Instant>,
    last_error: Option<(String, Instant)>,
}

/// Written by the display thread, read by the HTTP thread.
#[derive(Debug, Default)]
pub struct DisplayStatus {
    inner: Mutex<Inner>,
    /// vstack#119: the double press's switch, read for `mode` (None: no switch, no mode).
    switch: Option<std::sync::Arc<crate::preview_tap::PreviewSwitch>>,
    frames_presented: AtomicU64,
    write_errors: AtomicU64,
}

/// One read of [`DisplayStatus`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplaySnapshot {
    /// None: the display thread never started.
    pub phase: Option<DisplayPhase>,
    /// vstack#119: the picture the double press chose (`interkom`, `camera`, `camera_info`), read
    /// from the switch itself, so a press shows at once; shown or not, as `phase` tells.
    pub mode: Option<&'static str>,
    pub framebuffer: Option<Framebuffer>,
    /// What has the last picture. None: no picture yet, it did not reach the monitor, or the monitors
    /// changed since.
    pub presenter: Option<ShownBy>,
    /// The connected DRM connectors (`card1-HDMI-A-1`); None: the sysfs layout is unknown.
    pub connectors: Option<Vec<String>>,
    /// The NDI source shown, `local` for the local camera, None while nothing is shown.
    pub source: Option<String>,
    pub last_frame_age_ms: Option<u64>,
    pub frames_presented: u64,
    pub write_errors: u64,
    pub last_error: Option<String>,
    pub last_error_age_ms: Option<u64>,
}

impl DisplayStatus {
    /// A status whose `mode` follows the double press's `switch` (vstack#119).
    pub fn following(switch: std::sync::Arc<crate::preview_tap::PreviewSwitch>) -> Self {
        Self {
            switch: Some(switch),
            ..Self::default()
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // a poisoned lock still holds a valid state: the panic was elsewhere
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn note_phase(&self, phase: DisplayPhase) {
        let mut i = self.lock();
        i.phase = Some(phase);
        match phase {
            DisplayPhase::Receiving => {}
            DisplayPhase::Local | DisplayPhase::CameraInfo => i.source = Some("local".into()),
            _ => i.source = None,
        }
    }

    /// The NDI source the display thread receives (phase [`DisplayPhase::Receiving`]).
    pub fn note_receiving(&self, source: &str) {
        let mut i = self.lock();
        i.phase = Some(DisplayPhase::Receiving);
        i.source = Some(source.to_string());
    }

    pub fn note_framebuffer(&self, device: &str, width: u32, height: u32) {
        self.lock().framebuffer = Some(Framebuffer {
            device: device.to_string(),
            width,
            height,
        });
    }

    pub fn note_presenter(&self, presenter: Option<ShownBy>) {
        self.lock().presenter = presenter;
    }

    pub fn note_connectors(&self, connectors: Option<Vec<String>>) {
        self.lock().connectors = connectors;
    }

    /// One picture shown at `now`.
    pub fn note_presented(&self, now: Instant) {
        self.frames_presented.fetch_add(1, Ordering::Relaxed);
        self.lock().last_presented = Some(now);
    }

    /// One picture that could not be shown at `now`.
    pub fn note_write_error(&self, error: &str, now: Instant) {
        self.write_errors.fetch_add(1, Ordering::Relaxed);
        self.lock().last_error = Some((error.to_string(), now));
    }

    /// vstack#134: the display thread ended with the camera's off: nothing it said holds any more.
    /// The run's totals stay.
    pub fn note_stopped(&self) {
        *self.lock() = Inner::default();
    }

    pub fn snapshot(&self, now: Instant) -> DisplaySnapshot {
        let i = self.lock();
        DisplaySnapshot {
            phase: i.phase,
            mode: self.switch.as_ref().map(|s| s.source().mode()),
            framebuffer: i.framebuffer.clone(),
            presenter: i.presenter,
            connectors: i.connectors.clone(),
            source: i.source.clone(),
            last_frame_age_ms: i
                .last_presented
                .map(|t| now.saturating_duration_since(t).as_millis() as u64),
            frames_presented: self.frames_presented.load(Ordering::Relaxed),
            write_errors: self.write_errors.load(Ordering::Relaxed),
            last_error: i.last_error.as_ref().map(|(e, _)| e.clone()),
            last_error_age_ms: i
                .last_error
                .as_ref()
                .map(|(_, t)| now.saturating_duration_since(*t).as_millis() as u64),
        }
    }
}

impl DisplaySnapshot {
    /// Whether a monitor is there: a connected connector, or an unknown sysfs layout (`connectors`
    /// null) with the framebuffer open, where the picture goes rather than nowhere. Without a
    /// framebuffer an unknown layout is no monitor: no DRM driver gives one too, and before the first
    /// read `connectors` is null as well.
    pub fn connected(&self) -> bool {
        match &self.connectors {
            Some(c) => !c.is_empty(),
            None => self.framebuffer.is_some(),
        }
    }

    /// A frame was presented within [`DRAWING_WITHIN`].
    pub fn drawing(&self) -> bool {
        self.last_frame_age_ms
            .is_some_and(|a| a <= DRAWING_WITHIN.as_millis() as u64)
    }

    /// video.json's `display` object.
    pub fn to_json(&self) -> Value {
        json!({
            "state": self.phase.map_or("off", DisplayPhase::as_str),
            "mode": self.mode,
            "connected": self.connected(),
            "connectors": self.connectors,
            "framebuffer": self.framebuffer.as_ref().map(|f| json!({
                "device": f.device,
                "width": f.width,
                "height": f.height,
            })),
            "presenter": self.presenter.map(ShownBy::as_str),
            "source": self.source,
            "drawing": self.drawing(),
            "last_frame_age_ms": self.last_frame_age_ms,
            "frames_presented": self.frames_presented,
            "write_errors": self.write_errors,
            "last_error": self.last_error,
            "last_error_age_ms": self.last_error_age_ms,
        })
    }
}

#[cfg(test)]
#[path = "display_status_tests.rs"]
mod tests;
