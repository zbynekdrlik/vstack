//! The picture on the HDMI output through KMS (vstack#51). The decisions (which connector, which
//! mode, how a frame lands in the buffer) are pure and tested; `KmsOutput` is the glue over the
//! `drm` crate: the mode is set at run time, two dumb buffers are flipped on vblank, and a frame
//! counts as presented when its flip completed. Never fbdev: a mapped fbdev ran at ~10 fps on a
//! cambox (camera-box #1574), and it cannot set a mode without a kernel cmdline and a reboot.

use crate::config::{parse_output_mode, OutputMode, OutputSettings};
use anyhow::{anyhow, bail, Context, Result};
use drm::buffer::{Buffer as _, DrmFourcc};
use drm::control::{
    connector, crtc, dumbbuffer::DumbBuffer, framebuffer, Device as ControlDevice, Event, Mode,
    PageFlipFlags,
};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

/// How long a page flip may take before the output counts as stuck (a vblank is at most ~42 ms).
pub const FLIP_TIMEOUT: Duration = Duration::from_millis(250);

/// A connector as the decisions see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorView {
    /// The kernel's name, e.g. `HDMI-A-1`.
    pub name: String,
    pub connected: bool,
}

/// The connector to drive: `auto` = the first connected one; a name = that connector (any case),
/// connected or not, since an HDMI->SDI converter may not report a sink. A pin: never another.
pub fn pick_connector(conns: &[ConnectorView], want: &str) -> Option<usize> {
    if want == "auto" {
        return conns.iter().position(|c| c.connected);
    }
    conns.iter().position(|c| c.name.eq_ignore_ascii_case(want))
}

/// A mode as the decisions see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeView {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub preferred: bool,
    pub interlaced: bool,
}

/// Which mode to set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeChoice {
    /// One the connector lists.
    Listed(usize),
    /// A standard CEA timing the connector does not list (a converter's EDID may leave out the
    /// mode it needs, camera-box #1574: cam2's HDMI->SDI converter needs 1080p50).
    Cea(OutputMode),
}

/// `None` (auto) = the preferred progressive mode, else the first progressive, else the first.
/// A fixed mode = a listed progressive one of that size and rate, else its CEA timing, else none.
pub fn pick_mode(modes: &[ModeView], want: Option<OutputMode>) -> Option<ModeChoice> {
    let Some(want) = want else {
        return modes
            .iter()
            .position(|m| m.preferred && !m.interlaced)
            .or_else(|| modes.iter().position(|m| !m.interlaced))
            .or(if modes.is_empty() { None } else { Some(0) })
            .map(ModeChoice::Listed);
    };
    modes
        .iter()
        .position(|m| {
            !m.interlaced
                && m.width == want.width
                && m.height == want.height
                && m.refresh_hz == want.refresh_hz
        })
        .map(ModeChoice::Listed)
        .or_else(|| cea_timing(want).map(|_| ModeChoice::Cea(want)))
}

/// The CEA-861 timing of a common progressive mode: (clock kHz, h display/sync start/sync
/// end/total, v display/sync start/sync end/total), both syncs positive.
pub fn cea_timing(m: OutputMode) -> Option<(u32, [u16; 4], [u16; 4])> {
    Some(match (m.width, m.height, m.refresh_hz) {
        (1920, 1080, 60) => (148_500, [1920, 2008, 2052, 2200], [1080, 1084, 1089, 1125]),
        (1920, 1080, 50) => (148_500, [1920, 2448, 2492, 2640], [1080, 1084, 1089, 1125]),
        (1920, 1080, 30) => (74_250, [1920, 2008, 2052, 2200], [1080, 1084, 1089, 1125]),
        (1920, 1080, 25) => (74_250, [1920, 2448, 2492, 2640], [1080, 1084, 1089, 1125]),
        (1920, 1080, 24) => (74_250, [1920, 2558, 2602, 2750], [1080, 1084, 1089, 1125]),
        (1280, 720, 60) => (74_250, [1280, 1390, 1430, 1650], [720, 725, 730, 750]),
        (1280, 720, 50) => (74_250, [1280, 1720, 1760, 1980], [720, 725, 730, 750]),
        _ => return None,
    })
}

fn cea_mode(m: OutputMode) -> Option<Mode> {
    let (clock, h, v) = cea_timing(m)?;
    let mut name = [0 as std::ffi::c_char; 32];
    for (dst, src) in name
        .iter_mut()
        .zip(format!("{}x{}", m.width, m.height).bytes())
    {
        *dst = src as std::ffi::c_char;
    }
    Some(Mode::from(drm_ffi::drm_mode_modeinfo {
        clock,
        hdisplay: h[0],
        hsync_start: h[1],
        hsync_end: h[2],
        htotal: h[3],
        hskew: 0,
        vdisplay: v[0],
        vsync_start: v[1],
        vsync_end: v[2],
        vtotal: v[3],
        vscan: 0,
        vrefresh: m.refresh_hz,
        flags: drm_ffi::DRM_MODE_FLAG_PHSYNC | drm_ffi::DRM_MODE_FLAG_PVSYNC,
        type_: drm_ffi::DRM_MODE_TYPE_USERDEF,
        name,
    }))
}

/// A frame in this FourCC can be drawn: BGRX or BGRA (what the receiver asks the SDK for), whose
/// bytes are XRGB8888 in memory.
pub fn drawable(fourcc: u32) -> bool {
    fourcc == u32::from_le_bytes(*b"BGRX") || fourcc == u32::from_le_bytes(*b"BGRA")
}

/// A BGRX/BGRA picture (4 bytes a pixel) to draw.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

/// Draw `src` over the whole `dst` (XRGB8888, `pitch` bytes a row): a straight row copy when the
/// sizes match, else nearest-neighbour scaling. NDI's BGRX bytes are XRGB8888 in memory, so no
/// pixel conversion. A picture too short for its claimed size draws nothing (returns false).
pub fn draw(src: Picture<'_>, dst: &mut [u8], width: usize, height: usize, pitch: usize) -> bool {
    draw_with(src, dst, width, height, pitch, &mut Vec::new())
}

/// [`draw`] with the scaling's column map kept in `xs` across calls: rebuilt only when the sizes
/// change, never allocated per frame.
pub fn draw_with(
    src: Picture<'_>,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    xs: &mut Vec<usize>,
) -> bool {
    let row = src.width * 4;
    if src.width == 0
        || src.height == 0
        || src.stride < row
        || src.data.len() < src.stride * (src.height - 1) + row
        || pitch < width * 4
        || dst.len() < pitch * height
    {
        return false;
    }
    if src.width == width && src.height == height {
        for y in 0..height {
            dst[y * pitch..y * pitch + row]
                .copy_from_slice(&src.data[y * src.stride..y * src.stride + row]);
        }
        return true;
    }
    // The map is keyed by both widths: its first entry holds the source width it was built for.
    if xs.len() != width + 1 || xs[0] != src.width {
        xs.clear();
        xs.push(src.width);
        xs.extend((0..width).map(|x| x * src.width / width * 4));
    }
    for y in 0..height {
        let s = &src.data[(y * src.height / height) * src.stride..];
        let d = &mut dst[y * pitch..y * pitch + width * 4];
        for (px, &sx) in d.as_chunks_mut::<4>().0.iter_mut().zip(xs[1..].iter()) {
            px.copy_from_slice(&s[sx..sx + 4]);
        }
    }
    true
}

/// The DRM card nodes among `names` (a directory's entries): `card<N>` only, in number order.
pub fn card_nodes(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut cards: Vec<(u32, String)> = names
        .into_iter()
        .filter_map(|n| {
            let num = n.strip_prefix("card")?;
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((num.parse::<u32>().ok()?, format!("/dev/dri/{n}")))
        })
        .collect();
    cards.sort();
    cards.into_iter().map(|(_, p)| p).collect()
}

/// The card nodes in /dev/dri, and why an entry (or the directory) could not be read.
fn card_paths() -> (Vec<String>, Vec<String>) {
    let dir = match std::fs::read_dir("/dev/dri") {
        Ok(d) => d,
        Err(e) => return (Vec::new(), vec![format!("/dev/dri: {e}")]),
    };
    let (entries, errors) = vdisplay_config::split_read(dir, "/dev/dri entry");
    let names = entries
        .into_iter()
        .filter_map(|e| e.file_name().into_string().ok());
    (card_nodes(names), errors)
}

/// The DRM cards this box has, their connectors and the modes `output.mode` can take (the
/// progressive ones the sink lists), for `GET /api/sources`; and what could not be read, and why.
pub fn list_cards() -> (Vec<vdisplay_config::CardInfo>, Vec<String>) {
    let (paths, mut errors) = card_paths();
    let mut cards = Vec::new();
    for path in paths {
        match read_card(&path) {
            Ok((c, e)) => {
                cards.push(c);
                errors.extend(e);
            }
            Err(e) => errors.push(format!("{path}: {e}")),
        }
    }
    (cards, errors)
}

fn read_card(path: &str) -> std::io::Result<(vdisplay_config::CardInfo, Vec<String>)> {
    // Read only, and the connectors as last probed (no forced probe): a listing must not
    // disturb the output that is showing the picture.
    let card = Card(std::fs::OpenOptions::new().read(true).open(path)?);
    let res = card.resource_handles()?;
    let (infos, errors) = vdisplay_config::split_read(
        res.connectors()
            .iter()
            .map(|h| card.get_connector(*h, false)),
        &format!("{path} connector"),
    );
    let connectors = infos
        .into_iter()
        .map(|c| vdisplay_config::ConnectorInfo {
            name: c.to_string(),
            connected: c.state() == connector::State::Connected,
            modes: vdisplay_config::listed_modes(c.modes().iter().map(|m| {
                let (w, h) = m.size();
                (
                    w.into(),
                    h.into(),
                    m.vrefresh(),
                    m.flags().contains(drm::control::ModeFlags::INTERLACE),
                )
            })),
        })
        .collect();
    Ok((
        vdisplay_config::CardInfo {
            path: path.to_string(),
            connectors,
        },
        errors,
    ))
}

/// A shared read-write mapping of `len` bytes of a file at `offset`, unmapped on drop (vstack#51).
/// Each dumb buffer is mapped once for its whole life: mapping it per frame (drm 0.15's
/// `map_dumb_buffer`, whose `DumbMapping` borrows its buffer and so cannot be held beside it)
/// cost an mmap + munmap, ~2000 first-touch page faults and a TLB shootdown on every CPU per
/// 1080p frame, kernel work that took frames from camera-box's USB capture on a cambox.
pub struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is plain memory owned by this value; `&mut` access is exclusive.
unsafe impl Send for Mapping {}

impl Mapping {
    /// Map `len` bytes of `fd` at `offset` (shared, read-write).
    ///
    /// # Safety
    /// `fd` must back at least `len` bytes at `offset` for the mapping's whole life: a touch past
    /// the object's end is a SIGBUS, not an error.
    pub unsafe fn new(fd: BorrowedFd<'_>, offset: u64, len: usize) -> std::io::Result<Self> {
        if len == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "an empty mapping",
            ));
        }
        let off = libc::off_t::try_from(offset)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "offset"))?;
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                off,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let ptr = NonNull::new(p.cast::<u8>()).ok_or_else(std::io::Error::last_os_error)?;
        Ok(Self { ptr, len })
    }

    /// The mapped bytes.
    pub fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: `new` mapped `len` bytes read-write; they stay mapped until Drop.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: exactly the range `new` mapped, unmapped once.
        if unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) } != 0 {
            tracing::warn!(
                "kms: unmapping a buffer: {}",
                std::io::Error::last_os_error()
            );
        }
    }
}

struct Card(std::fs::File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Card {}
impl ControlDevice for Card {}

/// The HDMI output: a card, its CRTC driving the picked connector in the picked mode, and two
/// dumb buffers flipped in turn, each mapped once for its life.
pub struct KmsOutput {
    card: Card,
    crtc: crtc::Handle,
    buffers: Vec<(DumbBuffer, framebuffer::Handle, Mapping)>,
    back: usize,
    width: usize,
    height: usize,
    /// What the log and the status name it by: `card path / connector / WxH@Hz`.
    pub label: String,
    /// This process set the CRTC's mode (only then does Drop turn it off).
    mode_set: bool,
    /// The scaling's column map, kept across frames.
    xs: Vec<usize>,
}

impl KmsOutput {
    /// Open the configured output and set its mode (a blank picture until the first frame).
    pub fn open(cfg: &OutputSettings) -> Result<Self> {
        let want_mode = parse_output_mode(&cfg.mode).map_err(|e| anyhow!(e))?;
        let paths: Vec<String> = if cfg.card == "auto" {
            let (paths, errors) = card_paths();
            if paths.is_empty() && !errors.is_empty() {
                bail!("{}", errors.join("; "));
            }
            for e in &errors {
                tracing::warn!("kms: {e}");
            }
            paths
        } else {
            vec![cfg.card.clone()]
        };
        let mut last = anyhow!("no DRM card found");
        for path in paths {
            if !std::path::Path::new(&path).exists() {
                if cfg.card != "auto" {
                    bail!("{path}: no such DRM card");
                }
                continue;
            }
            match Self::open_card(&path, &cfg.connector, want_mode) {
                Ok(o) => return Ok(o),
                Err(e) => last = e.context(path),
            }
        }
        Err(last)
    }

    fn open_card(path: &str, want_conn: &str, want_mode: Option<OutputMode>) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .context("opening the card")?;
        let card = Card(file);
        let res = card
            .resource_handles()
            .context("reading the card's resources")?;
        let infos: Vec<connector::Info> = res
            .connectors()
            .iter()
            .filter_map(|h| card.get_connector(*h, true).ok())
            .collect();
        let views: Vec<ConnectorView> = infos
            .iter()
            .map(|i| ConnectorView {
                name: i.to_string(),
                connected: i.state() == connector::State::Connected,
            })
            .collect();
        let ci = pick_connector(&views, want_conn)
            .ok_or_else(|| anyhow!("connector {want_conn:?} not found among {views:?}"))?;
        let conn = &infos[ci];
        let modes: Vec<ModeView> = conn
            .modes()
            .iter()
            .map(|m| {
                let (w, h) = m.size();
                ModeView {
                    width: w.into(),
                    height: h.into(),
                    refresh_hz: m.vrefresh(),
                    preferred: m
                        .mode_type()
                        .contains(drm::control::ModeTypeFlags::PREFERRED),
                    interlaced: m.flags().contains(drm::control::ModeFlags::INTERLACE),
                }
            })
            .collect();
        let mode = match pick_mode(&modes, want_mode) {
            Some(ModeChoice::Listed(i)) => conn.modes()[i],
            Some(ModeChoice::Cea(m)) => {
                tracing::warn!(
                    "kms: {} does not list {}x{}@{}: setting its CEA timing",
                    views[ci].name,
                    m.width,
                    m.height,
                    m.refresh_hz
                );
                cea_mode(m).ok_or_else(|| anyhow!("no CEA timing for {m:?}"))?
            }
            None => bail!(
                "{}: no usable mode for {want_mode:?} among {modes:?}",
                views[ci].name
            ),
        };
        let crtc = conn
            .encoders()
            .iter()
            .filter_map(|e| card.get_encoder(*e).ok())
            .flat_map(|e| res.filter_crtcs(e.possible_crtcs()))
            .next()
            .ok_or_else(|| anyhow!("{}: no CRTC can drive it", views[ci].name))?;
        let (w, h) = mode.size();
        let label = format!("{path} {} {w}x{h}@{}", views[ci].name, mode.vrefresh());
        // Owned from here on: an error below drops it, and Drop frees whatever was made.
        let mut out = Self {
            card,
            crtc,
            buffers: Vec::new(),
            back: 1,
            width: w.into(),
            height: h.into(),
            label,
            mode_set: false,
            xs: Vec::new(),
        };
        for _ in 0..2 {
            let db = out
                .card
                .create_dumb_buffer((w.into(), h.into()), DrmFourcc::Xrgb8888, 32)
                .context("creating a dumb buffer")?;
            // DRM_IOCTL_MODE_MAP_DUMB gives the offset to mmap; the kernel sized the buffer at
            // least pitch x height (its pitch, our height).
            let len = db.pitch() as usize * usize::from(h);
            let made = drm_ffi::mode::dumbbuffer::map(out.card.as_fd(), db.handle().into(), 0, 0)
                .and_then(|m| unsafe { Mapping::new(out.card.as_fd(), m.offset, len) })
                .map(|mut map| {
                    map.bytes().fill(0);
                    map
                })
                .context("mapping a dumb buffer")
                .and_then(|map| {
                    out.card
                        .add_framebuffer(&db, 24, 32)
                        .map(|fb| (fb, map))
                        .context("adding a framebuffer")
                });
            match made {
                Ok((fb, map)) => out.buffers.push((db, fb, map)),
                Err(e) => {
                    let _ = out.card.destroy_dumb_buffer(db);
                    return Err(e);
                }
            }
        }
        out.card
            .set_crtc(
                crtc,
                Some(out.buffers[0].1),
                (0, 0),
                &[conn.handle()],
                Some(mode),
            )
            .context("setting the mode (is another process the DRM master?)")?;
        out.mode_set = true;
        tracing::info!("kms: output {} set", out.label);
        Ok(out)
    }

    /// Draw `pic` into the back buffer (mapped since open). `Some(took)` = drawn; `None` = the
    /// picture was unreadable and nothing changed. The picture is not needed after this: its
    /// buffer can go back before [`Self::flip`] waits a vblank.
    pub fn draw(&mut self, pic: Picture<'_>) -> Option<Duration> {
        let (db, _, map) = &mut self.buffers[self.back];
        let pitch = db.pitch() as usize;
        let started = Instant::now();
        draw_with(
            pic,
            map.bytes(),
            self.width,
            self.height,
            pitch,
            &mut self.xs,
        )
        .then(|| started.elapsed())
    }

    /// Flip the drawn back buffer in on the next vblank and wait for the flip (presented).
    pub fn flip(&mut self) -> Result<()> {
        let fb = self.buffers[self.back].1;
        self.card
            .page_flip(self.crtc, fb, PageFlipFlags::EVENT, None)
            .context("queueing a page flip")?;
        self.wait_flip()?;
        self.back ^= 1;
        Ok(())
    }

    fn wait_flip(&self) -> Result<()> {
        let deadline = std::time::Instant::now() + FLIP_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                bail!("page flip not completed within {FLIP_TIMEOUT:?}");
            }
            let mut pfd = libc::pollfd {
                fd: self.card.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Round up: a sub-millisecond remainder must still wait, not spin.
            let ms = left.as_micros().div_ceil(1000) as libc::c_int;
            let n = unsafe { libc::poll(&mut pfd, 1, ms) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e).context("polling the card");
            }
            if n == 0 {
                continue;
            }
            if pfd.revents & libc::POLLIN == 0 {
                // POLLERR / POLLHUP: a read would block past the deadline.
                bail!("the card reported poll events {:#x}", pfd.revents);
            }
            for ev in self.card.receive_events().context("reading card events")? {
                if matches!(ev, Event::PageFlip(f) if f.crtc == self.crtc) {
                    return Ok(());
                }
            }
        }
    }
}

impl Drop for KmsOutput {
    fn drop(&mut self) {
        // Stop scanning out before the buffers go. Should that fail, removing a framebuffer that a
        // CRTC still scans makes the kernel turn that CRTC off itself, so nothing shows a freed
        // buffer either way; a flip still pending completes or is dropped with the file.
        if self.mode_set {
            let _ = self.card.set_crtc(self.crtc, None, (0, 0), &[], None);
        }
        for (db, fb, map) in self.buffers.drain(..) {
            drop(map);
            let _ = self.card.destroy_framebuffer(fb);
            let _ = self.card.destroy_dumb_buffer(db);
        }
    }
}

#[cfg(test)]
#[path = "kms_tests.rs"]
mod tests;
