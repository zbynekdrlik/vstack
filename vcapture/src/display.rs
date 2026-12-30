//! Framebuffer display for HDMI output
//!
//! The kernel's framebuffer, /dev/fb0, and a received picture as the parts of a whole screen.

use anyhow::{Context, Result};
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;

use crate::preview_layout::{draw_scaled, Part, Picture, Rect};

// Framebuffer ioctl constants
const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
const FBIOPUT_VSCREENINFO: libc::c_ulong = 0x4601;
const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
/// Set the mode also when it is the one already set.
const FB_ACTIVATE_FORCE: u32 = 128;

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct FbVarScreenInfo {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    grayscale: u32,
    red: FbBitfield,
    green: FbBitfield,
    blue: FbBitfield,
    transp: FbBitfield,
    nonstd: u32,
    activate: u32,
    height: u32,
    width: u32,
    accel_flags: u32,
    // Timing
    pixclock: u32,
    left_margin: u32,
    right_margin: u32,
    upper_margin: u32,
    lower_margin: u32,
    hsync_len: u32,
    vsync_len: u32,
    sync: u32,
    vmode: u32,
    rotate: u32,
    colorspace: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct FbBitfield {
    offset: u32,
    length: u32,
    msb_right: u32,
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct FbFixScreenInfo {
    id: [u8; 16],
    smem_start: libc::c_ulong,
    smem_len: u32,
    fb_type: u32,
    type_aux: u32,
    visual: u32,
    xpanstep: u16,
    ypanstep: u16,
    ywrapstep: u16,
    line_length: u32,
    mmio_start: libc::c_ulong,
    mmio_len: u32,
    accel: u32,
    capabilities: u16,
    reserved: [u16; 2],
}

fn var_screen_info(file: &File) -> Result<FbVarScreenInfo> {
    let mut vinfo = FbVarScreenInfo::default();
    // SAFETY: the ioctl fills one struct of the kernel's layout.
    if unsafe { libc::ioctl(file.as_raw_fd(), FBIOGET_VSCREENINFO, &mut vinfo) } < 0 {
        anyhow::bail!("Failed to get framebuffer variable info");
    }
    Ok(vinfo)
}

/// The kernel's framebuffer, the one memory the monitor reads while nobody holds its card.
pub struct FramebufferDisplay {
    file: File,
    width: u32,
    height: u32,
    /// Bytes per row.
    line_length: u32,
}

impl FramebufferDisplay {
    /// Open the framebuffer device
    pub fn open(device: &str) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(device)
            .with_context(|| format!("Failed to open framebuffer: {}", device))?;

        let vinfo = var_screen_info(&file)?;

        // Get fixed screen info
        let mut finfo = FbFixScreenInfo::default();
        let ret = unsafe { libc::ioctl(file.as_raw_fd(), FBIOGET_FSCREENINFO, &mut finfo) };
        if ret < 0 {
            anyhow::bail!("Failed to get framebuffer fixed info");
        }

        tracing::info!(
            "Framebuffer: {}x{} {}bpp (line_length: {})",
            vinfo.xres,
            vinfo.yres,
            vinfo.bits_per_pixel,
            finfo.line_length
        );

        Ok(Self::over(file, vinfo.xres, vinfo.yres, finfo.line_length))
    }

    /// A screen of `width` x `height`, `line_length` bytes per row, in `file`.
    pub(crate) fn over(file: File, width: u32, height: u32, line_length: u32) -> Self {
        Self {
            file,
            width,
            height,
            line_length,
        }
    }

    /// Get display dimensions
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Write a whole picture, part by part, into the memory the monitor may be reading.
    pub fn show(&mut self, parts: &[Part]) -> Result<()> {
        for part in parts {
            part.write_at(&self.file, self.line_length as usize)?;
        }
        Ok(())
    }

    /// Have the kernel set its console's outputs again, unchanged: that lights a monitor that was
    /// plugged in while a program had the graphics card. Refused while one has it.
    pub fn light_up(&self) -> Result<()> {
        let mut vinfo = var_screen_info(&self.file)?;
        vinfo.activate = FB_ACTIVATE_FORCE;
        // SAFETY: the ioctl reads and fills the one struct.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), FBIOPUT_VSCREENINFO, &mut vinfo) } < 0 {
            return Err(std::io::Error::last_os_error()).context("set the framebuffer's mode");
        }
        Ok(())
    }

    /// Clear the display to black
    pub fn clear(&mut self) -> Result<()> {
        let (w, h) = self.dimensions();
        self.show(&[Part::Black(Rect { x: 0, y: 0, w, h })])
    }
}

/// A received picture on the whole screen: at its top left, black around it.
pub struct WholeScreen {
    bgra: Vec<u8>,
    width: u32,
    height: u32,
    screen: (u32, u32),
}

impl WholeScreen {
    /// #135: never larger than it came. A 1080p picture on a (possibly latched 4K phantom) screen
    /// stays 1:1, a larger one is scaled down to fit.
    pub fn of(data: &[u8], width: u32, height: u32, fourcc: u32, screen: (u32, u32)) -> Self {
        let mut bgra = to_bgra(data, width, height, fourcc);
        // a picture that came cut off is black where it ends
        bgra.resize(width as usize * height as usize * 4, 0);
        let (w, h) = clamp_render_dims(width, height, screen.0, screen.1);
        if (w, h) != (width, height) {
            bgra = scale_nearest_neighbor(&bgra, width, height, w, h);
        }
        Self {
            bgra,
            width: w,
            height: h,
            screen,
        }
    }

    pub fn parts(&self) -> [Part<'_>; 3] {
        let (w, h) = (self.width, self.height);
        let rect = |x, y, w, h| Rect { x, y, w, h };
        [
            Part::Pixels {
                rows: &self.bgra,
                stride: w as usize * 4,
                to: rect(0, 0, w, h),
            },
            Part::Black(rect(w, 0, self.screen.0 - w, h)),
            Part::Black(rect(0, h, self.screen.0, self.screen.1 - h)),
        ]
    }
}

/// vstack#134: the HDMI screen while the camera is off: black, the text console hidden. The console
/// is put in graphics mode as vdisplay does it, because nothing overdraws its cursor any more, and
/// checked again (a login that ends on tty1 brings the text back).
pub struct DarkScreen {
    fb_device: String,
    console: rig_core::console::Console,
}

impl DarkScreen {
    pub fn new(fb_device: &str) -> Self {
        Self {
            fb_device: fb_device.to_string(),
            console: rig_core::console::Console::default(),
        }
    }

    /// Black the screen out when off begins (`first`), and whenever the console had come back.
    pub fn keep(&mut self, first: bool) {
        let hidden = rig_core::console::hide();
        let came_back = matches!(hidden, Ok(rig_core::console::Outcome::Hidden { .. }));
        match self.console.report(hidden).0 {
            Some((true, line)) => tracing::warn!("{line}"),
            Some((false, line)) => tracing::info!("{line}"),
            None => {}
        }
        if !(first || came_back) {
            return;
        }
        // no framebuffer: no screen to black out
        if let Err(e) = FramebufferDisplay::open(&self.fb_device).and_then(|mut d| d.clear()) {
            tracing::info!("the screen was not blacked out: {e:#} (vstack#134)");
        }
    }
}

// Standalone conversion functions for testing and potential reuse
// These mirror the FramebufferDisplay methods but don't require a framebuffer

/// A picture in the FourCC the preview got it in, as BGRA for the framebuffer.
fn to_bgra(data: &[u8], width: u32, height: u32, fourcc: u32) -> Vec<u8> {
    match &fourcc.to_le_bytes() {
        b"UYVY" => convert_uyvy_to_bgra(data, width, height),
        // issue 1501: the local camera preview hands the capture's YUYV frames.
        b"YUYV" => yuv_to_bgra(data, width, height, fourcc),
        b"BGRA" | b"BGRX" => data.to_vec(),
        b"RGBA" => convert_rgba_to_bgra(data),
        name => {
            tracing::warn!(
                "Unknown fourcc: {} (0x{:08x}), treating as UYVY",
                String::from_utf8_lossy(name),
                fourcc
            );
            convert_uyvy_to_bgra(data, width, height)
        }
    }
}

/// A whole YUV picture as BGRA, the way layout 3 draws one (vstack#205).
fn yuv_to_bgra(data: &[u8], width: u32, height: u32, fourcc: u32) -> Vec<u8> {
    let picture = Picture {
        data,
        width,
        height,
        stride: width * 2,
        fourcc,
    };
    let whole = Rect {
        x: 0,
        y: 0,
        w: width,
        h: height,
    };
    let stride = width as usize * 4;
    let mut bgra = vec![0; stride * height as usize];
    draw_scaled(&picture, whole, &mut bgra, stride, whole);
    bgra
}

/// Convert UYVY to BGRA for the monitor
pub fn convert_uyvy_to_bgra(uyvy: &[u8], width: u32, height: u32) -> Vec<u8> {
    yuv_to_bgra(uyvy, width, height, u32::from_le_bytes(*b"UYVY"))
}

/// Convert RGBA to BGRA (standalone version for testing)
pub fn convert_rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut bgra = Vec::with_capacity(rgba.len());
    for chunk in rgba.as_chunks::<4>().0 {
        bgra.push(chunk[2]); // B
        bgra.push(chunk[1]); // G
        bgra.push(chunk[0]); // R
        bgra.push(chunk[3]); // A
    }
    bgra
}

/// Simple nearest-neighbor scaling
pub fn scale_nearest_neighbor(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let mut dst = vec![0u8; (dst_w * dst_h * 4) as usize];

    for dst_y in 0..dst_h {
        let src_y = (dst_y * src_h / dst_h).min(src_h - 1);
        for dst_x in 0..dst_w {
            let src_x = (dst_x * src_w / dst_w).min(src_w - 1);

            let src_idx = ((src_y * src_w + src_x) * 4) as usize;
            let dst_idx = ((dst_y * dst_w + dst_x) * 4) as usize;

            if src_idx + 3 < src.len() && dst_idx + 3 < dst.len() {
                dst[dst_idx] = src[src_idx];
                dst[dst_idx + 1] = src[src_idx + 1];
                dst[dst_idx + 2] = src[src_idx + 2];
                dst[dst_idx + 3] = src[src_idx + 3];
            }
        }
    }

    dst
}

/// Cap the render resolution so the display never SOFTWARE-UPSCALES beyond the
/// source (#135). Render at `min(fb, source)` per axis:
/// - source ≤ fb (e.g. 1080p source on a latched 4K phantom fb) → render 1:1 at the
///   source size (let the fb show it letterboxed); the killer `scale_nearest` 1080→4K
///   upscale (a per-pixel nested loop → 99.9% CPU) is NEVER taken.
/// - source > fb → downscale to the fb (cheap and necessary so it fits).
///
/// Upscaling a 1080p frame to 4K is pointless (no new detail) and heavy — the exact
/// CPU sink behind the pre-event cam1 incident (load 4.5, ~400ms emit latency).
pub fn clamp_render_dims(src_w: u32, src_h: u32, fb_w: u32, fb_h: u32) -> (u32, u32) {
    (src_w.min(fb_w), src_h.min(fb_h))
}

/// Decide whether a DRM connector is ACTIVELY DRIVING A REAL MONITOR — i.e. it is
/// the connector scanning out to the framebuffer AND a monitor is attached — from its
/// sysfs `status` / `enabled` / `modes` files (#135).
///
/// The framebuffer is scanned out by the connector whose `enabled == "enabled"`.
/// A real monitor on that connector reports `status=connected enabled=enabled
/// modes=[...]`. After hot-unplug, i915 leaves fb0 LATCHED at the old mode but the
/// connector flips to `status=disconnected enabled=disabled modes=[]` — a "phantom"
/// fb that opens and writes fine, so only this sysfs signal catches it.
///
/// We require BOTH `enabled=enabled` AND `status=connected`: a connector that is not
/// `enabled` is not driving the fb (so its presence is irrelevant to whether the fb is
/// real), and a `disconnected` connector has no monitor. This is the correct
/// granularity on a MULTI-connector box — a second connector with its own monitor does
/// NOT make the fb-driving connector's phantom state "connected".
pub fn connector_is_connected(status: &str, enabled: &str, _modes: &str) -> bool {
    status.trim() == "connected" && enabled.trim() == "enabled"
}

/// Whether the framebuffer is driven by a connector with a REAL monitor — i.e. at
/// least one DRM connector under `drm_class_dir` (normally `/sys/class/drm`) is both
/// `enabled` and `connected` (#135). Reads each `card*-<connector>/status` (+`enabled`)
/// sysfs file (a plain file read — NO `drm` crate, which is probe-feature-only; the
/// `--display` runtime mode is default-feature).
///
/// Returns `Some(true)` when an enabled+connected connector exists (render),
/// `Some(false)` when connectors are readable but NONE is enabled+connected (the
/// fb-driving connector is a phantom — skip render), or `None` when no connector status
/// could be read at all (sysfs absent / unexpected layout) — the caller falls back to
/// rendering (never silently go dark on an unknown layout). Requiring `enabled`
/// scopes the check to the connector actually scanning out to the fb, so a second
/// connector's monitor on a multi-connector box cannot defeat the phantom-fb gate.
pub fn any_connector_connected(drm_class_dir: &str) -> Option<bool> {
    connected_connectors(drm_class_dir).map(|c| !c.is_empty())
}

/// vstack#106: the sysfs names (`card1-HDMI-A-1`: two cards can both have an `HDMI-A-1`) of the
/// connectors that drive the framebuffer with a real monitor, by [`connector_is_connected`]. `Some(vec![])` when connectors
/// are readable and none is; `None` when no connector status could be read at all.
pub fn connected_connectors(drm_class_dir: &str) -> Option<Vec<String>> {
    connectors_where(drm_class_dir, connector_is_connected)
}

/// vstack#178: the connectors with a monitor on them, lit or not. The kernel's console lights no new
/// monitor while a program has the card, so one that was plugged in then is `connected` and not
/// `enabled` until the card is given back.
pub fn plugged_connectors(drm_class_dir: &str) -> Option<Vec<String>> {
    connectors_where(drm_class_dir, |status, _, _| status.trim() == "connected")
}

/// The connectors `is` says yes to, by their `status`, `enabled` and `modes`, in the order of names.
fn connectors_where(
    drm_class_dir: &str,
    is: impl Fn(&str, &str, &str) -> bool,
) -> Option<Vec<String>> {
    let entries = std::fs::read_dir(drm_class_dir).ok()?;
    let mut saw_any_status = false;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        // Connector dirs are like `cardN-HDMI-A-1`; they contain a `status` file.
        let status_path = path.join("status");
        if let Ok(status) = std::fs::read_to_string(&status_path) {
            saw_any_status = true;
            let enabled = std::fs::read_to_string(path.join("enabled")).unwrap_or_default();
            let modes = std::fs::read_to_string(path.join("modes")).unwrap_or_default();
            if is(&status, &enabled, &modes) {
                found.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    found.sort();
    saw_any_status.then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_render_dims_never_upscales_beyond_source() {
        // The incident: a 1080p source upscaled 1080->4K to a latched phantom fb ->
        // 99.9% CPU. Render dims must be capped to the source so an oversized fb never
        // triggers a heavy software upscale; render 1:1 and let the fb show it letterboxed.
        assert_eq!(
            clamp_render_dims(1920, 1080, 3840, 2160),
            (1920, 1080),
            "1080p source on a 4K fb => render 1:1 (1920x1080), NOT upscaled to 4K"
        );
    }

    #[test]
    fn clamp_render_dims_downscales_to_fb_when_source_larger() {
        // A source LARGER than the fb is still capped to the fb (downscale is cheap and
        // necessary so the frame fits) — only UPSCALING beyond source is forbidden.
        assert_eq!(
            clamp_render_dims(3840, 2160, 1920, 1080),
            (1920, 1080),
            "4K source on a 1080p fb => downscale to fb (1920x1080)"
        );
    }

    #[test]
    fn clamp_render_dims_matches_when_equal() {
        // The light, correct case (cam4: 1080p source, 1080p monitor) renders 1:1.
        assert_eq!(clamp_render_dims(1920, 1080, 1920, 1080), (1920, 1080));
    }

    #[test]
    fn clamp_render_dims_caps_each_axis_independently() {
        // src 1920x1080, fb 1280x2160: width capped to 1280 (fb<src), height capped to
        // 1080 (src<fb) — never exceed source on any axis.
        assert_eq!(clamp_render_dims(1920, 1080, 1280, 2160), (1280, 1080));
    }

    // ----- #135: connector-presence detection (skip render to a phantom fb) -----

    #[test]
    fn connector_connected_when_status_connected() {
        // cam2/cam4 real monitor: status=connected enabled=enabled modes=[1920x1080,...]
        assert!(connector_is_connected(
            "connected",
            "enabled",
            "1920x1080\n1280x720\n"
        ));
    }

    #[test]
    fn connector_disconnected_phantom_fb() {
        // The phantom/latched fb after hot-unplug: status=disconnected enabled=disabled
        // modes=[]. fb0 stays latched but NO monitor is present -> must NOT render.
        assert!(!connector_is_connected("disconnected", "disabled", ""));
    }

    #[test]
    fn connector_status_trims_whitespace() {
        // sysfs files carry a trailing newline.
        assert!(connector_is_connected(
            "connected\n",
            "enabled\n",
            "1920x1080\n"
        ));
        assert!(!connector_is_connected(
            "disconnected\n",
            "disabled\n",
            "\n"
        ));
    }

    #[test]
    fn connector_disconnected_even_if_enabled_lingers() {
        // status is the authoritative monitor-presence signal; a disconnected connector
        // is "no monitor" regardless of a lingering enabled flag.
        assert!(!connector_is_connected(
            "disconnected",
            "enabled",
            "1920x1080\n"
        ));
    }

    #[test]
    fn connector_connected_but_not_enabled_is_not_driving_fb() {
        // A connector with a monitor but NOT enabled is not scanning out to the fb — so
        // it must NOT count as "the fb is real". This is the multi-connector key case:
        // a second monitor on an unused connector must not mask the fb-driving
        // connector's phantom state.
        assert!(!connector_is_connected(
            "connected",
            "disabled",
            "1920x1080\n"
        ));
    }

    fn write_connector(dir: &std::path::Path, name: &str, status: &str, enabled: &str) {
        let c = dir.join(name);
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("status"), status).unwrap();
        std::fs::write(c.join("enabled"), enabled).unwrap();
        std::fs::write(c.join("modes"), "1920x1080\n").unwrap();
    }

    #[test]
    fn any_connector_none_when_no_status_files() {
        // Unknown / non-DRM layout (no connector has a status file) => None, so the
        // caller renders rather than silently going dark.
        let tmp = std::env::temp_dir().join(format!("cb-drm-none-{}", std::process::id()));
        std::fs::create_dir_all(tmp.join("renderD128")).unwrap();
        std::fs::create_dir_all(tmp.join("version")).unwrap();
        assert_eq!(any_connector_connected(tmp.to_str().unwrap()), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// vstack#178: a monitor the console has not lit counts, an output without one does not.
    #[test]
    fn plugged_connectors_names_the_ones_with_a_monitor() {
        let tmp = tempfile::tempdir().unwrap();
        write_connector(tmp.path(), "card1-HDMI-A-1", "connected\n", "enabled\n");
        write_connector(tmp.path(), "card1-HDMI-A-2", "connected\n", "disabled\n");
        write_connector(tmp.path(), "card1-DP-1", "disconnected\n", "enabled\n");
        let names = plugged_connectors(tmp.path().to_str().unwrap());
        assert_eq!(names.unwrap(), ["card1-HDMI-A-1", "card1-HDMI-A-2"]);
    }

    #[test]
    fn connected_connectors_names_the_ones_driving_a_monitor() {
        // vstack#106: the live cam2 layout again, by name
        let tmp = std::env::temp_dir().join(format!("cb-drm-names-{}", std::process::id()));
        write_connector(&tmp, "card1-HDMI-A-3", "connected\n", "enabled\n");
        write_connector(&tmp, "card1-HDMI-A-1", "disconnected\n", "disabled\n");
        write_connector(&tmp, "card1-HDMI-A-2", "connected\n", "enabled\n");
        std::fs::create_dir_all(tmp.join("renderD128")).unwrap();
        assert_eq!(
            connected_connectors(tmp.to_str().unwrap()),
            Some(vec![
                "card1-HDMI-A-2".to_string(),
                "card1-HDMI-A-3".to_string()
            ])
        );
        let _ = std::fs::remove_dir_all(&tmp);
        let tmp = std::env::temp_dir().join(format!("cb-drm-names0-{}", std::process::id()));
        write_connector(&tmp, "card0-DP-1", "disconnected\n", "disabled\n");
        assert_eq!(connected_connectors(tmp.to_str().unwrap()), Some(vec![]));
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(connected_connectors("/no/such/drm/dir/xyz"), None);
    }

    #[test]
    fn any_connector_none_when_dir_missing() {
        assert_eq!(any_connector_connected("/no/such/drm/dir/xyz"), None);
    }

    #[test]
    fn any_connector_true_when_an_enabled_connected_connector_exists() {
        // Live cam2 layout: HDMI-A-1 disconnected, A-2 connected+enabled, A-3
        // disconnected. Non-connector dirs (no status) are skipped. => Some(true).
        let tmp = std::env::temp_dir().join(format!("cb-drm-true-{}", std::process::id()));
        write_connector(&tmp, "card1-HDMI-A-1", "disconnected\n", "disabled\n");
        write_connector(&tmp, "card1-HDMI-A-2", "connected\n", "enabled\n");
        write_connector(&tmp, "card1-HDMI-A-3", "disconnected\n", "disabled\n");
        std::fs::create_dir_all(tmp.join("renderD128")).unwrap(); // no status file
        assert_eq!(any_connector_connected(tmp.to_str().unwrap()), Some(true));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn any_connector_false_when_fb_connector_phantom_despite_other_monitor() {
        // The multi-connector phantom case: the fb-driving connector (A-1) hot-unplugged
        // (disconnected+disabled = phantom latched fb), while a SECOND monitor sits on a
        // non-enabled connector (A-2 connected but NOT enabled — not scanning out to the
        // fb). Requiring enabled+connected => Some(false) => skip render (the gate is NOT
        // defeated by the second monitor).
        let tmp = std::env::temp_dir().join(format!("cb-drm-phantom-{}", std::process::id()));
        write_connector(&tmp, "card1-HDMI-A-1", "disconnected\n", "disabled\n");
        write_connector(&tmp, "card1-HDMI-A-2", "connected\n", "disabled\n");
        assert_eq!(any_connector_connected(tmp.to_str().unwrap()), Some(false));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn incident_scenario_no_heavy_upscale_to_phantom_4k_fb() {
        // The pre-event cam1 incident (#135, #105 TDD bar): 1080p source, fb latched at
        // 4K, monitor hot-unplugged so the connector is disconnected. The display path
        // MUST do NEITHER a heavy 1080->4K software upscale NOR a write to the phantom
        // fb. Both guards independently neutralize the incident:
        //   1. connector disconnected => render skipped entirely (no fb write at all)
        let phantom_disconnected = connector_is_connected("disconnected", "disabled", "");
        assert!(!phantom_disconnected, "phantom fb => render is skipped");
        //   2. even if the gate were bypassed, the render is capped to source (1:1),
        //      so the 99.9%-CPU 1080->4K nested-loop upscale is never executed.
        assert_eq!(
            clamp_render_dims(1920, 1080, 3840, 2160),
            (1920, 1080),
            "no 1080->4K upscale even if connector check is bypassed"
        );
        // No-regression on the healthy case (cam4 / live cam2: connected 1080p monitor,
        // 1080p fb): render proceeds 1:1 (no upscale, no skip).
        assert!(connector_is_connected(
            "connected",
            "enabled",
            "1920x1080\n"
        ));
        assert_eq!(clamp_render_dims(1920, 1080, 1920, 1080), (1920, 1080));
    }

    /// Each format a preview brings, a black and a white pixel; an unknown one is taken as UYVY.
    #[test]
    fn a_frame_of_any_format_reaches_the_monitor_as_bgra() {
        let want = [0, 0, 0, 255, 255, 255, 255, 255];
        let uyvy = [128, 16, 128, 235];
        let rgb = [0, 0, 0, 255, 255, 255, 255, 255];
        for (fourcc, data) in [
            (b"UYVY", &uyvy[..]),
            (b"YUYV", &[16, 128, 235, 128]),
            (b"BGRA", &rgb),
            (b"BGRX", &rgb),
            (b"RGBA", &rgb),
            (b"NV12", &uyvy),
        ] {
            let got = to_bgra(data, 2, 1, u32::from_le_bytes(*fourcc));
            assert_eq!(got, want, "{}", String::from_utf8_lossy(fourcc));
        }
        // red and blue change places in RGBA only
        let to = |f: &[u8; 4]| to_bgra(&[1, 2, 3, 4], 1, 1, u32::from_le_bytes(*f));
        assert_eq!(to(b"RGBA"), [3, 2, 1, 4]);
        assert_eq!(to(b"BGRA"), [1, 2, 3, 4]);
    }

    /// A picture smaller than the screen is black around, a larger one is scaled down, one of the
    /// screen's size fills it; whatever was there before is gone each time.
    #[test]
    fn a_picture_fills_the_whole_screen() {
        use std::os::unix::fs::FileExt;
        let fourcc = u32::from_le_bytes(*b"BGRA");
        let read = |fb: &FramebufferDisplay| {
            // nothing goes past the screen's end, which a file would grow for
            assert_eq!(fb.file.metadata().unwrap().len(), 48);
            let mut bytes = [0; 48];
            fb.file.read_exact_at(&mut bytes, 0).unwrap();
            bytes
        };
        // a 3x3 screen, its rows 16 bytes apart in the framebuffer
        for (w, h) in [(2, 2), (3, 3), (3, 1), (1, 3), (6, 6)] {
            let value = |x, y| (100 + y * w + x) as u8;
            let data: Vec<u8> = (0..h)
                .flat_map(|y| (0..w).flat_map(move |x| [value(x, y); 4]))
                .collect();
            let picture = WholeScreen::of(&data, w, h, fourcc, (3, 3));
            let file = tempfile::tempfile().unwrap();
            file.write_all_at(&[9; 48], 0).unwrap();
            let mut fb = FramebufferDisplay::over(file, 3, 3, 16);
            fb.show(&picture.parts()).unwrap();
            for (i, b) in read(&fb).iter().enumerate() {
                let (x, y) = (i as u32 % 16 / 4, i as u32 / 16);
                let want = match x {
                    3 => 9, // the row's padding is no pixel
                    _ if w == 6 => value(2 * x, 2 * y),
                    _ if x < w && y < h => value(x, y),
                    _ => 0,
                };
                assert_eq!(*b, want, "{w}x{h}: {x}, {y}");
            }
            fb.clear().unwrap();
            for (i, b) in read(&fb).iter().enumerate() {
                assert_eq!(*b, if i % 16 < 12 { 0 } else { 9 }, "{i}");
            }
        }
    }

    #[test]
    fn a_picture_cut_off_is_black_where_it_ends() {
        let fourcc = u32::from_le_bytes(*b"BGRA");
        let picture = WholeScreen::of(&[7; 5], 1, 2, fourcc, (1, 2));
        let mut page = [9; 8];
        for part in picture.parts() {
            part.draw(&mut page, 4).unwrap();
        }
        assert_eq!(page, [7, 7, 7, 7, 7, 0, 0, 0]);
    }

    #[test]
    fn test_uyvy_to_bgra_black() {
        // Black in UYVY: Y=16 (video black), U=128, V=128
        // UYVY format: U Y0 V Y1
        let uyvy = vec![128, 16, 128, 16]; // 2 black pixels
        let bgra = convert_uyvy_to_bgra(&uyvy, 2, 1);

        // limited-range black is the monitor's black
        assert_eq!(bgra.len(), 8); // 2 pixels * 4 bytes
                                   // First pixel BGRA
        assert!(bgra[0] == 0, "Blue should be dark: {}", bgra[0]);
        assert!(bgra[1] == 0, "Green should be dark: {}", bgra[1]);
        assert!(bgra[2] == 0, "Red should be dark: {}", bgra[2]);
        assert_eq!(bgra[3], 255, "Alpha should be 255");
    }

    #[test]
    fn test_uyvy_to_bgra_white() {
        // White in UYVY: Y=235 (video white), U=128, V=128
        let uyvy = vec![128, 235, 128, 235]; // 2 white pixels
        let bgra = convert_uyvy_to_bgra(&uyvy, 2, 1);

        assert_eq!(bgra.len(), 8);
        // limited-range white is the monitor's white
        assert!(bgra[0] == 255, "Blue should be bright: {}", bgra[0]);
        assert!(bgra[1] == 255, "Green should be bright: {}", bgra[1]);
        assert!(bgra[2] == 255, "Red should be bright: {}", bgra[2]);
        assert_eq!(bgra[3], 255);
    }

    #[test]
    fn test_uyvy_to_bgra_red() {
        // Red in UYVY: Y=81, U=90, V=240 (approximate)
        let uyvy = vec![90, 81, 240, 81];
        let bgra = convert_uyvy_to_bgra(&uyvy, 2, 1);

        assert_eq!(bgra.len(), 8);
        // Red channel should be high, blue/green low
        assert!(bgra[2] > bgra[0], "Red > Blue for red pixel");
        assert!(bgra[2] > bgra[1], "Red > Green for red pixel");
    }

    #[test]
    fn test_uyvy_to_bgra_green() {
        // Green in UYVY: Y=145, U=54, V=34 (approximate)
        let uyvy = vec![54, 145, 34, 145];
        let bgra = convert_uyvy_to_bgra(&uyvy, 2, 1);

        assert_eq!(bgra.len(), 8);
        // Green channel should be highest
        assert!(bgra[1] > bgra[0], "Green > Blue for green pixel");
        assert!(bgra[1] > bgra[2], "Green > Red for green pixel");
    }

    #[test]
    fn test_uyvy_to_bgra_blue() {
        // Blue in UYVY: Y=41, U=240, V=110 (approximate)
        let uyvy = vec![240, 41, 110, 41];
        let bgra = convert_uyvy_to_bgra(&uyvy, 2, 1);

        assert_eq!(bgra.len(), 8);
        // Blue channel should be highest
        assert!(bgra[0] > bgra[1], "Blue > Green for blue pixel");
        assert!(bgra[0] > bgra[2], "Blue > Red for blue pixel");
    }

    #[test]
    fn each_row_of_a_yuv_picture_is_read_from_its_own_place() {
        let (black, white) = ([128, 16, 128, 16], [128, 235, 128, 235]);
        let uyvy = [black, black, white, white].concat();
        let bgra = convert_uyvy_to_bgra(&uyvy, 4, 2);
        let (first, second) = bgra.split_at(16);
        assert_eq!(first, [0, 0, 0, 255].repeat(4));
        assert_eq!(second, [255; 16]);
    }

    #[test]
    fn test_uyvy_to_bgra_output_size() {
        // 4x2 image in UYVY = 4*2*2 = 16 bytes
        let uyvy = vec![128u8; 16];
        let bgra = convert_uyvy_to_bgra(&uyvy, 4, 2);

        // 4x2 in BGRA = 4*2*4 = 32 bytes
        assert_eq!(bgra.len(), 32);
    }

    #[test]
    fn test_rgba_to_bgra_swap() {
        // RGBA: R=255, G=128, B=64, A=200
        let rgba = vec![255, 128, 64, 200];
        let bgra = convert_rgba_to_bgra(&rgba);

        assert_eq!(bgra.len(), 4);
        assert_eq!(bgra[0], 64, "B should be from R position");
        assert_eq!(bgra[1], 128, "G stays in place");
        assert_eq!(bgra[2], 255, "R should be from B position");
        assert_eq!(bgra[3], 200, "A stays in place");
    }

    #[test]
    fn test_rgba_to_bgra_multiple_pixels() {
        // 2 pixels
        let rgba = vec![
            255, 0, 0, 255, // Red pixel
            0, 255, 0, 255, // Green pixel
        ];
        let bgra = convert_rgba_to_bgra(&rgba);

        assert_eq!(bgra.len(), 8);
        // First pixel (was RGBA red, now BGRA)
        assert_eq!(bgra[0], 0); // B
        assert_eq!(bgra[1], 0); // G
        assert_eq!(bgra[2], 255); // R
        assert_eq!(bgra[3], 255); // A

        // Second pixel (was RGBA green, now BGRA)
        assert_eq!(bgra[4], 0); // B
        assert_eq!(bgra[5], 255); // G
        assert_eq!(bgra[6], 0); // R
        assert_eq!(bgra[7], 255); // A
    }

    #[test]
    fn test_scale_nearest_passthrough() {
        // Same size should be identity (but creates new buffer)
        let src = vec![1, 2, 3, 4, 5, 6, 7, 8]; // 2x1 image
        let dst = scale_nearest_neighbor(&src, 2, 1, 2, 1);

        assert_eq!(dst.len(), 8);
        assert_eq!(dst, src);
    }

    #[test]
    fn test_scale_nearest_downscale_2x() {
        // 4x2 → 2x1 (4x downscale)
        // Source: 4 pixels wide, 2 tall
        let mut src = vec![0u8; 4 * 2 * 4];
        // Set pixel (0,0) to red
        src[0] = 0;
        src[1] = 0;
        src[2] = 255;
        src[3] = 255;
        // Set pixel (2,0) to green
        src[8] = 0;
        src[9] = 255;
        src[10] = 0;
        src[11] = 255;

        let dst = scale_nearest_neighbor(&src, 4, 2, 2, 1);

        assert_eq!(dst.len(), 8); // 2 pixels * 4 bytes
                                  // First output pixel should sample from (0,0) area - red
        assert_eq!(dst[2], 255, "First pixel should be red");
        // Second output pixel should sample from (2,0) area - green
        assert_eq!(dst[5], 255, "Second pixel should be green");
    }

    #[test]
    fn test_scale_nearest_upscale_2x() {
        // 2x1 → 4x2 (4x upscale)
        let src = vec![
            255, 0, 0, 255, // Blue pixel
            0, 255, 0, 255, // Green pixel
        ];

        let dst = scale_nearest_neighbor(&src, 2, 1, 4, 2);

        assert_eq!(dst.len(), 4 * 2 * 4);
        // All pixels in left half should be blue
        assert_eq!(dst[0], 255, "Pixel (0,0) should be blue");
        assert_eq!(dst[4], 255, "Pixel (1,0) should be blue");
        // All pixels in right half should be green
        assert_eq!(dst[9], 255, "Pixel (2,0) should be green");
        assert_eq!(dst[13], 255, "Pixel (3,0) should be green");
    }

    #[test]
    fn test_scale_nearest_odd_dimensions() {
        // 3x3 → 5x5 (non-integer scale factor)
        let src = vec![128u8; 3 * 3 * 4];
        let dst = scale_nearest_neighbor(&src, 3, 3, 5, 5);

        assert_eq!(dst.len(), 5 * 5 * 4);
        // All pixels should have value 128
        for chunk in dst.chunks(4) {
            assert_eq!(chunk[0], 128);
        }
    }

    #[test]
    fn test_uyvy_to_bgra_empty_input() {
        let uyvy: Vec<u8> = vec![];
        let bgra = convert_uyvy_to_bgra(&uyvy, 0, 0);
        assert!(bgra.is_empty());
    }

    #[test]
    fn test_rgba_to_bgra_empty_input() {
        let rgba: Vec<u8> = vec![];
        let bgra = convert_rgba_to_bgra(&rgba);
        assert!(bgra.is_empty());
    }

    #[test]
    fn test_uyvy_to_bgra_large_frame() {
        // Full HD frame
        let width = 1920u32;
        let height = 1080u32;
        let uyvy = vec![128u8; (width * height * 2) as usize];
        let bgra = convert_uyvy_to_bgra(&uyvy, width, height);

        assert_eq!(bgra.len(), (width * height * 4) as usize);
    }

    #[test]
    fn test_yuv_clamping() {
        // Test that extreme YUV values clamp properly and don't overflow
        // Max Y, extreme U/V that would cause overflow without clamping
        let uyvy = vec![255, 255, 255, 255];
        let bgra = convert_uyvy_to_bgra(&uyvy, 2, 1);

        // Should produce 2 pixels (8 bytes) without panicking
        assert_eq!(bgra.len(), 8);
        // Values should be valid u8 (this mainly tests no panic occurred)
        assert!(!bgra.is_empty());
    }
}
