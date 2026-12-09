//! The picture on the HDMI output through KMS (vstack#51). The decisions (which connector, which
//! mode, how a frame lands in the buffer) are pure and tested; `KmsOutput` is the glue over the
//! `drm` crate: the mode is set at run time, dumb buffers (two at open, more as the picture's wait
//! needs, vstack#51) are drawn on a frame's arrival and flipped on vblank when it is due, and a
//! frame counts as presented when its flip completed. Never fbdev: a mapped fbdev ran at ~10 fps on a
//! cambox (camera-box #1574), and it cannot set a mode without a kernel cmdline and a reboot.

use crate::config::{parse_output_mode, OutputMode, OutputSettings};
pub use crate::draw::*;
use crate::present::{Canvas, Screen};
use anyhow::{anyhow, bail, Context, Result};
use drm::buffer::{Buffer as _, DrmFourcc};
use drm::control::{
    connector, crtc, dumbbuffer::DumbBuffer, framebuffer, plane, property, Device as ControlDevice,
    Event, FbCmd2Flags, Mode, PageFlipFlags,
};
use drm::Device as _;
use std::ops::Range;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

/// How long a page flip may take before the output counts as stuck (a vblank is at most ~42 ms).
pub const FLIP_TIMEOUT: Duration = Duration::from_millis(250);

/// A connector as the decisions see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorView {
    /// The kernel's name, e.g. `HDMI-A-1`.
    pub name: String,
    pub connected: bool,
    /// Another screen of this process drives it (vstack#67).
    pub held: bool,
}

/// The connector to drive: `auto` = the first connected one no other screen holds; a name = that
/// connector (any case), connected or not, since an HDMI->SDI converter may not report a sink. A
/// pin: never another (a held pin is still picked, and the open refuses it by name).
pub fn pick_connector(conns: &[ConnectorView], want: &str) -> Option<usize> {
    if want == "auto" {
        return conns.iter().position(|c| c.connected && !c.held);
    }
    conns.iter().position(|c| c.name.eq_ignore_ascii_case(want))
}

/// The first of `candidates` (a connector's possible CRTCs, in the kernel's order) that no other
/// screen holds (vstack#67: two outputs on one card must not share a CRTC).
pub fn pick_free<T: PartialEq + Copy>(
    candidates: impl IntoIterator<Item = T>,
    held: &[T],
) -> Option<T> {
    candidates.into_iter().find(|c| !held.contains(c))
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
    /// The dumb buffers by index, each with its framebuffer and its mapping (held for its life).
    /// The drawer draws only into a buffer the pool gave it and the flip thread reads only a
    /// framebuffer handle, so the lock is held for moments; a new buffer takes the write lock.
    buffers: RwLock<Vec<OutBuffer>>,
    width: usize,
    height: usize,
    /// What the log and the status name it by: `card path / connector / WxH@Hz`.
    pub label: String,
    /// The buffers' pixel format (vstack#51).
    format: OutFormat,
    /// This process set the CRTC's mode (only then does Drop turn it off).
    mode_set: bool,
    /// The connector and CRTC this output leased from its card's master (vstack#67). Declared
    /// last: it frees them for another screen only after `card` (the lease's fd) has closed.
    _lease: Lease,
}

/// A card this process holds as the DRM master while any screen's output leases from it
/// (vstack#67). Only the master may set a mode, and only one fd is the master, so every screen
/// of the process takes a DRM lease of {connector, CRTC, primary plane} from this one fd: the
/// lease fd is that screen's own master, with its own page-flip events.
struct MasterCard {
    card: Card,
    /// The (connector, CRTC) pairs the screens hold.
    held: Mutex<Vec<(connector::Handle, crtc::Handle)>>,
}

/// The cards held as master, by path. Weak: a card closes when its last lease is gone, as a
/// single output's card did before, so a master another process held meanwhile is retried fresh.
static MASTERS: Mutex<Vec<(String, Weak<MasterCard>)>> = Mutex::new(Vec::new());

fn master_card(path: &str) -> Result<Arc<MasterCard>> {
    let mut masters = MASTERS.lock().unwrap_or_else(|e| e.into_inner());
    masters.retain(|(_, w)| w.strong_count() > 0);
    if let Some(m) = masters
        .iter()
        .find(|(p, _)| p == path)
        .and_then(|(_, w)| w.upgrade())
    {
        return Ok(m);
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .context("opening the card")?;
    let m = Arc::new(MasterCard {
        card: Card(file),
        held: Mutex::new(Vec::new()),
    });
    masters.push((path.to_string(), Arc::downgrade(&m)));
    Ok(m)
}

/// A screen's hold on a connector and a CRTC of a master card; dropping it frees them.
struct Lease {
    master: Arc<MasterCard>,
    pair: (connector::Handle, crtc::Handle),
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.master
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|p| *p != self.pair);
    }
}

/// One output buffer: the dumb buffer, its framebuffer, its mapping (drawn under its own lock).
struct OutBuffer {
    db: DumbBuffer,
    fb: framebuffer::Handle,
    map: Mutex<Mapping>,
}

/// A dumb buffer as ADDFB2 takes it: one plane in the buffer's FourCC (drm 0.15 implements
/// `PlanarBuffer` only for its GBM-like types).
struct Packed<'a>(&'a DumbBuffer);

impl drm::buffer::PlanarBuffer for Packed<'_> {
    fn size(&self) -> (u32, u32) {
        self.0.size()
    }
    fn format(&self) -> DrmFourcc {
        self.0.format()
    }
    fn modifier(&self) -> Option<drm::buffer::DrmModifier> {
        None
    }
    fn pitches(&self) -> [u32; 4] {
        [self.0.pitch(), 0, 0, 0]
    }
    fn handles(&self) -> [Option<drm::buffer::Handle>; 4] {
        [Some(self.0.handle()), None, None, None]
    }
    fn offsets(&self) -> [u32; 4] {
        [0; 4]
    }
}

/// `DRM_PLANE_TYPE_PRIMARY`, the value of a plane's `type` property.
const PLANE_TYPE_PRIMARY: u64 = 1;

/// The primary plane `crtc` scans out through, and the FourCCs it takes (vstack#51). Needs the
/// universal-planes client cap: without it the kernel lists overlay planes only.
fn primary_plane(
    card: &Card,
    res: &drm::control::ResourceHandles,
    crtc: crtc::Handle,
) -> Result<(plane::Handle, Vec<u32>)> {
    card.set_client_capability(drm::ClientCapability::UniversalPlanes, true)
        .context("asking for universal planes")?;
    for h in card.plane_handles().context("listing the planes")? {
        let info = card.get_plane(h).context("reading a plane")?;
        if !res.filter_crtcs(info.possible_crtcs()).contains(&crtc) {
            continue;
        }
        let props = card
            .get_properties(h)
            .context("reading a plane's properties")?;
        let primary = props.iter().any(|(p, v)| {
            *v == PLANE_TYPE_PRIMARY
                && card
                    .get_property(*p)
                    .is_ok_and(|i| i.name().to_bytes() == b"type")
        });
        if primary {
            return Ok((h, info.formats().to_vec()));
        }
    }
    bail!("no primary plane for the CRTC")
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
        let master = master_card(path)?;
        let card = &master.card;
        // Held from the pick to the lease: two screens opening at once never pick one CRTC.
        let mut held = master.held.lock().unwrap_or_else(|e| e.into_inner());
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
                held: held.iter().any(|(c, _)| *c == i.handle()),
            })
            .collect();
        let ci = pick_connector(&views, want_conn)
            .ok_or_else(|| anyhow!("connector {want_conn:?} not found among {views:?}"))?;
        if views[ci].held {
            bail!(
                "{} is driven by another screen of this process",
                views[ci].name
            );
        }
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
        let held_crtcs: Vec<crtc::Handle> = held.iter().map(|(_, c)| *c).collect();
        let crtc = pick_free(
            conn.encoders()
                .iter()
                .filter_map(|e| card.get_encoder(*e).ok())
                .flat_map(|e| res.filter_crtcs(e.possible_crtcs())),
            &held_crtcs,
        )
        .ok_or_else(|| anyhow!("{}: no free CRTC can drive it", views[ci].name))?;
        let (w, h) = mode.size();
        let label = format!("{path} {} {w}x{h}@{}", views[ci].name, mode.vrefresh());
        // The primary plane's formats decide the buffers' (vstack#51); unreadable = XRGB8888.
        // Every note is logged once the output is set: a failing open is retried every RETRY,
        // and only its final error is logged (deduplicated by the caller).
        let mut notes: Vec<String> = Vec::new();
        // The lease needs the CRTC's primary plane (the master asked for universal planes).
        let plane = primary_plane(card, &res, crtc)?;
        let chosen = choose_format(&plane.1, w.into());
        let (_, lease_fd) = card
            .create_lease(
                &[conn.handle().into(), crtc.into(), plane.0.into()],
                libc::O_CLOEXEC as u32,
            )
            .context(
                "leasing the connector from the card's master (is another process the DRM master?)",
            )?;
        held.push((conn.handle(), crtc));
        drop(held);
        let lease = Lease {
            master: master.clone(),
            pair: (conn.handle(), crtc),
        };
        let lessee = Card(std::fs::File::from(lease_fd));
        lessee
            .set_client_capability(drm::ClientCapability::UniversalPlanes, true)
            .context("asking the lease for universal planes")?;
        let plane = Some(plane);
        let formats = plane.as_ref().map_or(&[][..], |p| &p.1[..]);
        // Owned from here on: an error below drops it, and Drop frees whatever was made.
        let mut out = Self {
            card: lessee,
            crtc,
            buffers: RwLock::new(Vec::new()),
            width: w.into(),
            height: h.into(),
            format: chosen,
            label,
            mode_set: false,
            _lease: lease,
        };
        let mut failed: Option<anyhow::Error> = None;
        for format in format_attempts(chosen) {
            if let Some(e) = failed.take() {
                notes.push(format!("{e:#}; falling back to {}", format.name()));
                out.free_buffers();
            }
            out.format = format;
            let set = out.make_buffers(format).and_then(|()| {
                out.card
                    .set_crtc(crtc, Some(out.fb(0)?), (0, 0), &[conn.handle()], Some(mode))
                    .context("setting the mode (is another process the DRM master?)")
            });
            match set {
                Ok(()) => break,
                Err(e) => failed = Some(e.context(format.name())),
            }
        }
        if let Some(e) = failed {
            // the refused YUV attempt goes with the final error
            return Err(notes.into_iter().fold(e, |e, n| e.context(n)));
        }
        for n in &notes {
            tracing::warn!("kms: {}: {n}", out.label);
        }
        out.mode_set = true;
        if let (true, Some((plane, _))) = (out.format.is_yuv(), &plane) {
            out.set_yuv_properties(*plane);
        }
        tracing::info!(
            "kms: output {} set, {} buffers (the primary plane takes {})",
            out.label,
            out.format.name(),
            formats
                .iter()
                .map(|f| DrmFourcc::try_from(*f)
                    .map_or_else(|_| format!("{f:#010x}"), |f| f.to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        );
        Ok(out)
    }

    /// The two dumb buffers the open sets (index 0 is scanned out first), in `format`. A failure
    /// leaves what was made in `buffers`.
    fn make_buffers(&mut self, format: OutFormat) -> Result<()> {
        self.format = format;
        for _ in 0..2 {
            self.add_buffer()?;
        }
        Ok(())
    }

    fn free_buffers(&mut self) {
        let buffers = self.buffers.get_mut().unwrap_or_else(|e| e.into_inner());
        for b in buffers.drain(..) {
            drop(b.map);
            let _ = self.card.destroy_framebuffer(b.fb);
            let _ = self.card.destroy_dumb_buffer(b.db);
        }
    }

    /// Buffer `idx`'s framebuffer.
    fn fb(&self, idx: usize) -> Result<framebuffer::Handle> {
        self.buffers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(idx)
            .map(|b| b.fb)
            .ok_or_else(|| anyhow!("no output buffer {idx}"))
    }

    /// BT.709 limited range on the plane ([`YUV_PROPERTIES`]), where it has the property; a
    /// failure only warns (i915's defaults are these).
    fn set_yuv_properties(&self, plane: plane::Handle) {
        let props = match self.card.get_properties(plane) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("kms: reading the plane's properties: {e}");
                return;
            }
        };
        for (name, want) in YUV_PROPERTIES {
            let found = props.iter().find_map(|(h, _)| {
                let info = self.card.get_property(*h).ok()?;
                (info.name().to_bytes() == name.as_bytes()).then_some((*h, info))
            });
            let Some((h, info)) = found else {
                tracing::info!("kms: the plane has no {name}");
                continue;
            };
            let value = match info.value_type() {
                property::ValueType::Enum(e) => {
                    let (_, values) = e.values();
                    enum_value(
                        values
                            .iter()
                            .filter_map(|v| Some((v.value(), v.name().to_str().ok()?))),
                        want,
                    )
                }
                _ => None,
            };
            match value.map(|v| self.card.set_property(plane, h, v)) {
                Some(Ok(())) => tracing::info!("kms: plane {name} = {want}"),
                Some(Err(e)) => tracing::warn!("kms: setting {name} = {want}: {e}"),
                None => tracing::warn!("kms: the plane's {name} has no {want:?}"),
            }
        }
    }

    /// The output buffers' format.
    pub fn format(&self) -> OutFormat {
        self.format
    }

    /// How many buffers exist.
    pub fn buffer_count(&self) -> usize {
        self.buffers.read().unwrap_or_else(|e| e.into_inner()).len()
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

impl Canvas for KmsOutput {
    fn format(&self) -> OutFormat {
        self.format
    }

    /// The output's height in rows.
    fn height(&self) -> usize {
        self.height
    }

    /// One buffer's size (pitch x height).
    fn buffer_bytes(&self) -> usize {
        self.buffers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .first()
            .map_or(0, |b| b.db.pitch() as usize * self.height)
    }

    /// One more dumb buffer in the output's format, mapped once for its life and cleared (black:
    /// Y 16, U/V 128 for YUV), with its framebuffer; its index. vstack#51: the picture's wait for
    /// the sound holds drawn buffers, so the drawer adds one when none is free (up to its pool's
    /// bound).
    fn add_buffer(&self) -> Result<usize> {
        let (w, h) = (self.width as u32, self.height as u32);
        let format = self.format;
        let db = self
            .card
            .create_dumb_buffer((w, h), format.fourcc(), format.bpp())
            .context("creating a dumb buffer")?;
        // DRM_IOCTL_MODE_MAP_DUMB gives the offset to mmap; the kernel sized the buffer at
        // least pitch x height (its pitch, our height).
        let len = db.pitch() as usize * self.height;
        let made = drm_ffi::mode::dumbbuffer::map(self.card.as_fd(), db.handle().into(), 0, 0)
            .and_then(|m| unsafe { Mapping::new(self.card.as_fd(), m.offset, len) })
            .map(|mut map| {
                clear(map.bytes(), format);
                map
            })
            .context("mapping a dumb buffer")
            .and_then(|map| {
                // ADDFB2 with the buffer's own FourCC (legacy ADDFB knows RGB depths only)
                self.card
                    .add_planar_framebuffer(&Packed(&db), FbCmd2Flags::empty())
                    .map(|fb| (fb, map))
                    .context("adding a framebuffer")
            });
        match made {
            Ok((fb, map)) => {
                let mut buffers = self.buffers.write().unwrap_or_else(|e| e.into_inner());
                buffers.push(OutBuffer {
                    db,
                    fb,
                    map: Mutex::new(map),
                });
                Ok(buffers.len() - 1)
            }
            Err(e) => {
                let _ = self.card.destroy_dumb_buffer(db);
                Err(e)
            }
        }
    }

    /// Draw the output rows `rows` of a frame in `fourcc` into buffer `idx` (mapped since it was
    /// made); `false` = the picture was unreadable (or no such buffer). Only the drawer draws, and
    /// only into a buffer nothing scans out.
    fn draw_rows(
        &self,
        idx: usize,
        fourcc: u32,
        pic: Picture<'_>,
        rows: Range<usize>,
        maps: &mut ColumnMaps,
    ) -> bool {
        let buffers = self.buffers.read().unwrap_or_else(|e| e.into_inner());
        let Some(b) = buffers.get(idx) else {
            return false;
        };
        let pitch = b.db.pitch() as usize;
        let mut map = b.map.lock().unwrap_or_else(|e| e.into_inner());
        draw_frame_rows(
            fourcc,
            pic,
            self.format,
            map.bytes(),
            self.width,
            self.height,
            pitch,
            maps,
            rows,
        )
    }
}

impl Screen for KmsOutput {
    fn label(&self) -> &str {
        &self.label
    }

    /// Flip buffer `idx` in on the next vblank and wait for the flip (presented).
    fn flip_to(&self, idx: usize) -> Result<()> {
        let fb = self.fb(idx)?;
        self.card
            .page_flip(self.crtc, fb, PageFlipFlags::EVENT, None)
            .context("queueing a page flip")?;
        self.wait_flip()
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
        self.free_buffers();
    }
}

#[cfg(test)]
#[path = "kms_tests.rs"]
mod tests;
