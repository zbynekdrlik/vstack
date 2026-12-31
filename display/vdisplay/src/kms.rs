//! The picture on the HDMI output through KMS (vstack#51). The decisions (which connector, which
//! mode, how a frame lands in the buffer) are pure and tested; `KmsOutput` is the glue over the
//! `drm` crate: the mode is set at run time, dumb buffers (two at open, more as the picture's wait
//! needs, vstack#51) are drawn on a frame's arrival and flipped on vblank when it is due, and a
//! frame counts as presented when its flip completed. Never fbdev: a mapped fbdev ran at ~10 fps on a
//! cambox (camera-box #1574), and it cannot set a mode without a kernel cmdline and a reboot.

use crate::comeback::mix_rows;
use crate::config::{parse_output_mode, OutputMode, OutputSettings, Part};
pub use crate::draw::*;
use crate::present::{Canvas, Fade, Screen};
use anyhow::{anyhow, bail, Context, Result};
use drm::buffer::{Buffer as _, DrmFourcc};
use drm::control::{
    connector, crtc, dumbbuffer::DumbBuffer, framebuffer, plane, property, Device as ControlDevice,
    Event, FbCmd2Flags, Mode, PageFlipFlags,
};
use drm::Device as _;
use std::ops::Range;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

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

/// Each dumb buffer is mapped once for its whole life (vstack#51), the type shared with the test
/// painter (vstack#95).
pub use rig_core::mapping::Mapping;

struct Card(std::fs::File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl drm::Device for Card {}
impl ControlDevice for Card {}

/// How long one refresh of `mode` takes, from its own timing: its rate in Hz is rounded.
fn period(mode: &drm::control::Mode) -> Duration {
    refresh_period(mode.clock(), mode.hsync().2, mode.vsync().2)
}

/// `htotal` x `vtotal` pixels at `khz`; zero without a clock.
pub fn refresh_period(khz: u32, htotal: u16, vtotal: u16) -> Duration {
    let pixels = u64::from(htotal) * u64::from(vtotal);
    Duration::from_nanos((pixels * 1_000_000).checked_div(khz.into()).unwrap_or(0))
}

/// The moment `stamp` of the clock that shows `clock` at `now` (the kernel stamps a flip with
/// its refresh on CLOCK_MONOTONIC).
pub fn instant_of(stamp: Duration, clock: Duration, now: Instant) -> Instant {
    now.checked_sub(clock.saturating_sub(stamp)).unwrap_or(now)
}

fn monotonic() -> Duration {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: a plain out-parameter of the right type.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// The HDMI output: a card, its CRTC driving the picked connector in the picked mode, and two
/// dumb buffers flipped in turn, each mapped once for its life.
pub struct KmsOutput {
    card: Card,
    crtc: crtc::Handle,
    /// The dumb buffers by index, each with its framebuffer and its mapping (held for its life).
    /// The drawer draws only into a buffer the pool gave it and the flip thread reads only a
    /// framebuffer handle, so the lock is held for moments; a new buffer takes the write lock.
    buffers: RwLock<Vec<OutBuffer>>,
    /// The buffers' size: the mode's, or the part's when the card makes it large.
    width: usize,
    height: usize,
    /// The part of each picture this screen shows (vstack#215).
    part: Option<Part>,
    /// What the log and the status name it by: `card path / connector / WxH@Hz`.
    pub label: String,
    /// The buffers' pixel format (vstack#51).
    format: OutFormat,
    /// The mode's refresh period, and when the last flip's refresh began (vstack#130).
    period: Duration,
    refreshed: Mutex<Option<Instant>>,
    /// This process set the CRTC's mode (only then does Drop turn it off).
    mode_set: bool,
    /// The connector and CRTC this output leased from its card's master (vstack#67). Declared
    /// last: it frees them for another screen only after `card` (the lease's fd) has closed.
    _lease: Lease,
}

/// What one card's screens hold (vstack#67): per screen, its connector, the CRTC driving it and
/// that CRTC's primary plane. Two screens never share any of the three.
#[derive(Debug)]
pub struct Holds<C, R, P> {
    held: Vec<(C, R, P)>,
}

impl<C, R, P> Default for Holds<C, R, P> {
    fn default() -> Self {
        Self { held: Vec::new() }
    }
}

impl<C: PartialEq + Copy, R: PartialEq + Copy, P: PartialEq + Copy> Holds<C, R, P> {
    pub fn connector_held(&self, c: C) -> bool {
        self.held.iter().any(|h| h.0 == c)
    }

    pub fn crtcs(&self) -> Vec<R> {
        self.held.iter().map(|h| h.1).collect()
    }

    pub fn planes(&self) -> Vec<P> {
        self.held.iter().map(|h| h.2).collect()
    }

    pub fn take(&mut self, t: (C, R, P)) {
        self.held.push(t);
    }

    /// Free one hold of `t` (a screen's own; another's is never touched).
    pub fn free(&mut self, t: (C, R, P)) {
        if let Some(i) = self.held.iter().position(|h| *h == t) {
            self.held.remove(i);
        }
    }

    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}

/// A screen's hold on a card: freed when dropped, for another screen to take.
pub struct Claim<C: PartialEq + Copy, R: PartialEq + Copy, P: PartialEq + Copy> {
    holds: Arc<Mutex<Holds<C, R, P>>>,
    held: (C, R, P),
}

impl<C: PartialEq + Copy, R: PartialEq + Copy, P: PartialEq + Copy> Claim<C, R, P> {
    /// Take `t` in `holds` (whose lock the caller holds as `guard`: the pick and the take are
    /// one step).
    pub fn take(
        holds: &Arc<Mutex<Holds<C, R, P>>>,
        guard: &mut Holds<C, R, P>,
        t: (C, R, P),
    ) -> Self {
        guard.take(t);
        Self {
            holds: holds.clone(),
            held: t,
        }
    }
}

impl<C: PartialEq + Copy, R: PartialEq + Copy, P: PartialEq + Copy> Drop for Claim<C, R, P> {
    fn drop(&mut self) {
        self.holds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .free(self.held);
    }
}

/// Things open by path while anything uses them (vstack#67: the cards held as DRM master). A
/// card closes when its last user is gone, as a lone output's card did before, so a master
/// another process held meanwhile is retried fresh.
pub struct Registry<T> {
    open: Mutex<Vec<(String, Weak<T>)>>,
}

impl<T> Default for Registry<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Registry<T> {
    pub const fn new() -> Self {
        Self {
            open: Mutex::new(Vec::new()),
        }
    }

    /// `path` as open now, or `open()` it.
    pub fn get(&'static self, path: &str, open: impl FnOnce() -> Result<T>) -> Result<Opened<T>> {
        let mut list = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = list
            .iter()
            .find(|(p, _)| p == path)
            .and_then(|(_, w)| w.upgrade())
        {
            return Ok(Opened {
                it: Some(t),
                from: self,
            });
        }
        let t = Arc::new(open()?);
        list.push((path.to_string(), Arc::downgrade(&t)));
        Ok(Opened {
            it: Some(t),
            from: self,
        })
    }

    /// How many paths are open now.
    pub fn count(&self) -> usize {
        self.open.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Drop a user under the lock: the last one closes the thing and leaves the list before any
    /// `get` can look, so a concurrent open never makes a second (non-master) fd beside a
    /// closing one.
    fn release(&self, it: Option<Arc<T>>) {
        let mut list = self.open.lock().unwrap_or_else(|e| e.into_inner());
        drop(it);
        list.retain(|(_, w)| w.strong_count() > 0);
    }
}

/// A user of a [`Registry`] entry.
pub struct Opened<T: 'static> {
    it: Option<Arc<T>>,
    from: &'static Registry<T>,
}

impl<T> std::ops::Deref for Opened<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.it.as_ref().expect("held until dropped")
    }
}

impl<T> Clone for Opened<T> {
    fn clone(&self) -> Self {
        Self {
            it: self.it.clone(),
            from: self.from,
        }
    }
}

impl<T> Drop for Opened<T> {
    fn drop(&mut self) {
        self.from.release(self.it.take());
    }
}

/// A card this process holds as the DRM master while any screen's output leases from it
/// (vstack#67). Only the master may set a mode, and only one fd is the master, so every screen
/// of the process takes a DRM lease of {connector, CRTC, primary plane} from this one fd: the
/// lease fd is that screen's own master, with its own page-flip events.
struct MasterCard {
    card: Card,
    holds: Arc<Mutex<Holds<connector::Handle, crtc::Handle, plane::Handle>>>,
}

static MASTERS: Registry<MasterCard> = Registry::new();

/// A screen's lease of a card's connector, CRTC and plane (the lessee fd is the output's own
/// card). Declared in this order: the hold is freed, then the master card released.
struct Lease {
    _claim: Claim<connector::Handle, crtc::Handle, plane::Handle>,
    _master: Opened<MasterCard>,
}

/// A connector another screen of this process drives (vstack#67): the error `open` prefers over
/// another card's "not found".
#[derive(Debug)]
pub struct HeldElsewhere(pub String);

impl std::fmt::Display for HeldElsewhere {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is driven by another screen of this process", self.0)
    }
}

impl std::error::Error for HeldElsewhere {}

/// The open's refusal of a connector another screen drives: a [`HeldElsewhere`], so an
/// open that tries several cards keeps it over a later one's "not found" ([`Failures`]).
pub fn refuse_held(view: &ConnectorView) -> Result<()> {
    if view.held {
        return Err(HeldElsewhere(view.name.clone()).into());
    }
    Ok(())
}

/// The card's connectors that could be read, by handle, as last probed (`get(handle, force)`
/// with force off): a forced probe of a connector another screen shows on may retrain its
/// link, so only the chosen one is probed afresh (vstack#67 review).
pub fn read_connectors<H: Copy, I>(
    handles: &[H],
    get: impl Fn(H, bool) -> Option<I>,
) -> Vec<(H, I)> {
    handles
        .iter()
        .filter_map(|h| get(*h, false).map(|i| (*h, i)))
        .collect()
}

/// The cards an open tried, `auto` or after the named one (vstack#67): the error it ends with is
/// the first "driven by another screen" (it says more than a later card's "not found"), else the
/// last card's.
#[derive(Default)]
pub struct Failures {
    held: Option<anyhow::Error>,
    last: Option<anyhow::Error>,
}

impl Failures {
    pub fn note(&mut self, e: anyhow::Error) {
        if self.held.is_none() && e.downcast_ref::<HeldElsewhere>().is_some() {
            self.held = Some(e);
        } else {
            self.last = Some(e);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_none() && self.last.is_none()
    }

    pub fn error(self) -> anyhow::Error {
        self.held
            .or(self.last)
            .unwrap_or_else(|| anyhow!("no DRM card found"))
    }
}

/// The card has no connector of the screen's name (vstack#216).
#[derive(Debug)]
pub struct NoConnector {
    pub want: String,
    pub has: Vec<String>,
}

impl std::fmt::Display for NoConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no output {}, it has {}", self.want, self.has.join(", "))
    }
}

impl std::error::Error for NoConnector {}

/// Why [`pick_connector`] picked none of `conns`.
pub fn no_pick(conns: &[ConnectorView], want: &str) -> anyhow::Error {
    if want == "auto" {
        let each: Vec<String> = conns
            .iter()
            .map(|c| {
                let why = if c.held { "taken" } else { "nothing connected" };
                format!("{} {why}", c.name)
            })
            .collect();
        return anyhow!("no free output with a monitor: {}", each.join(", "));
    }
    NoConnector {
        want: want.to_string(),
        has: conns.iter().map(|c| c.name.clone()).collect(),
    }
    .into()
}

/// Open a screen's output on one of the box's `cards`; `named` = the card the settings name,
/// `None` = `auto`. A card's number is no name (the kernel gives it in the order the drivers come
/// up, vstack#216), so a named card that is not there, or has no such connector, gives way to the
/// one that has it, and the second value says so. Any other fault of the named card is its error:
/// a passing one must not move the picture to another card's monitor.
pub fn open_on<T>(
    named: Option<&str>,
    cards: &[String],
    mut open: impl FnMut(&str) -> Result<T>,
) -> Result<(T, Option<String>)> {
    let mut not_it = None;
    if let Some(named) = named {
        if cards.iter().any(|c| c == named) {
            match open(named) {
                Ok(o) => return Ok((o, None)),
                Err(e) => {
                    let absent = e.downcast_ref::<NoConnector>().is_some();
                    let e = e.context(named.to_string());
                    if !absent {
                        return Err(e);
                    }
                    not_it = Some(format!("{e:#}"));
                }
            }
        } else {
            not_it = Some(format!("{named}: no such DRM card"));
        }
    }
    let mut failed = Failures::default();
    for path in cards.iter().filter(|c| Some(c.as_str()) != named) {
        match open(path) {
            Ok(o) => {
                let note = not_it.map(|n| format!("{n}; {path} is used, set the card to auto"));
                return Ok((o, note));
            }
            Err(e) => failed.note(e.context(path.clone())),
        }
    }
    Err(match not_it {
        None => failed.error(),
        Some(n) if failed.is_empty() => anyhow!(n),
        Some(n) => anyhow!("{n}; {:#}", failed.error()),
    })
}

/// A primary plane a CRTC could scan out through, as the pick sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneView<P> {
    pub handle: P,
    /// It can drive this CRTC and no other (the CRTC's own primary).
    pub only_this: bool,
}

/// The primary plane to lease with a CRTC (vstack#67): the kernel lets a lessee set a mode and
/// flip only through `crtc->primary`, so only the CRTC's own plane (a primary that drives it
/// alone), never one another screen holds; none = the open fails (vstack#67 review: any other
/// plane fails at `set_crtc` while it takes a plane from another screen).
pub fn pick_plane<P: PartialEq + Copy>(planes: &[PlaneView<P>], held: &[P]) -> Option<P> {
    planes
        .iter()
        .find(|p| p.only_this && !held.contains(&p.handle))
        .map(|p| p.handle)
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

/// The primary plane `crtc` scans out through ([`pick_plane`], never one in `held`), and the
/// FourCCs it takes (vstack#51). Needs the universal-planes client cap: without it the kernel
/// lists overlay planes only.
fn primary_plane(
    card: &Card,
    res: &drm::control::ResourceHandles,
    crtc: crtc::Handle,
    held: &[plane::Handle],
) -> Result<(plane::Handle, Vec<u32>)> {
    card.set_client_capability(drm::ClientCapability::UniversalPlanes, true)
        .context("asking for universal planes")?;
    let mut views = Vec::new();
    let mut formats = Vec::new();
    for h in card.plane_handles().context("listing the planes")? {
        let info = card.get_plane(h).context("reading a plane")?;
        let crtcs = res.filter_crtcs(info.possible_crtcs());
        if !crtcs.contains(&crtc) {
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
            views.push(PlaneView {
                handle: h,
                only_this: crtcs.len() == 1,
            });
            formats.push((h, info.formats().to_vec()));
        }
    }
    let pick =
        pick_plane(&views, held).ok_or_else(|| anyhow!("no free primary plane for the CRTC"))?;
    let f = formats
        .into_iter()
        .find(|(h, _)| *h == pick)
        .map(|(_, f)| f)
        .unwrap_or_default();
    Ok((pick, f))
}

impl KmsOutput {
    /// Open the configured output and set its mode (a blank picture until the first frame).
    /// `connector`: the screen's key, a connector name or `auto` (vstack#67). `part`: what it
    /// shows of each picture (vstack#215).
    /// Also what the operator should know of the card that was opened ([`open_on`]).
    pub fn open(
        cfg: &OutputSettings,
        part: Option<Part>,
        connector: &str,
    ) -> Result<(Self, Option<String>)> {
        let want_mode = parse_output_mode(&cfg.mode).map_err(|e| anyhow!(e))?;
        let (cards, errors) = card_paths();
        if cards.is_empty() && !errors.is_empty() {
            bail!("{}", errors.join("; "));
        }
        for e in &errors {
            tracing::warn!("kms: {e}");
        }
        let named = (cfg.card != "auto").then_some(cfg.card.as_str());
        open_on(named, &cards, |path| {
            Self::open_card(path, connector, want_mode, part)
        })
    }

    fn open_card(
        path: &str,
        want_conn: &str,
        want_mode: Option<OutputMode>,
        part: Option<Part>,
    ) -> Result<Self> {
        let master = MASTERS.get(path, || {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .context("opening the card")?;
            Ok(MasterCard {
                card: Card(file),
                holds: Arc::default(),
            })
        })?;
        let card = &master.card;
        // Held from the pick to the lease: two screens opening at once never pick one CRTC.
        let mut held = master.holds.lock().unwrap_or_else(|e| e.into_inner());
        let res = card
            .resource_handles()
            .context("reading the card's resources")?;
        let mut infos: Vec<connector::Info> = read_connectors(res.connectors(), |h, force| {
            card.get_connector(h, force).ok()
        })
        .into_iter()
        .map(|(_, i)| i)
        .collect();
        let views: Vec<ConnectorView> = infos
            .iter()
            .map(|i| ConnectorView {
                name: i.to_string(),
                connected: i.state() == connector::State::Connected,
                held: held.connector_held(i.handle()),
            })
            .collect();
        let ci = pick_connector(&views, want_conn).ok_or_else(|| no_pick(&views, want_conn))?;
        refuse_held(&views[ci])?;
        // only the chosen connector is probed afresh: its sink and modes as they are now
        if let Ok(fresh) = card.get_connector(infos[ci].handle(), true) {
            infos[ci] = fresh;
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
        let held_crtcs = held.crtcs();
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
        let plane = primary_plane(card, &res, crtc, &held.planes())?;
        let chosen = choose_format(&plane.1, w.into());
        let (_, lease_fd) = card
            .create_lease(
                &[conn.handle().into(), crtc.into(), plane.0.into()],
                libc::O_CLOEXEC as u32,
            )
            .context(
                "leasing the connector from the card's master (is another process the DRM master?)",
            )?;
        let claim = Claim::take(&master.holds, &mut held, (conn.handle(), crtc, plane.0));
        drop(held);
        let lease = Lease {
            _claim: claim,
            _master: master.clone(),
        };
        let lessee = Card(std::fs::File::from(lease_fd));
        lessee
            .set_client_capability(drm::ClientCapability::UniversalPlanes, true)
            .context("asking the lease for universal planes")?;
        let (plane, formats) = plane;
        // Owned from here on: an error below drops it, and Drop frees whatever was made.
        let mut out = Self {
            card: lessee,
            crtc,
            buffers: RwLock::new(Vec::new()),
            width: w.into(),
            height: h.into(),
            part,
            format: chosen,
            label,
            period: period(&mode),
            refreshed: Mutex::default(),
            mode_set: false,
            _lease: lease,
        };
        let mut failed: Option<anyhow::Error> = None;
        let mut by_card = false;
        for (format, card) in output_attempts(chosen, part.is_some()) {
            let way = if card { ", large by the card" } else { "" };
            if let Some(e) = failed.take() {
                notes.push(format!("{e:#}; falling back to {}{way}", format.name()));
                out.free_buffers();
            }
            let set = match part.filter(|_| card) {
                Some(p) => out.show_part(format, p, plane, conn.handle(), mode),
                None => {
                    (out.width, out.height) = (w.into(), h.into());
                    out.make_buffers(format)
                        .and_then(|()| out.set_mode(out.fb(0)?, conn.handle(), mode))
                }
            };
            by_card = card;
            match set {
                Ok(()) => break,
                Err(e) => failed = Some(e.context(format!("{}{way}", format.name()))),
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
        if out.format.is_yuv() {
            out.set_yuv_properties(plane);
        }
        if let Some(p) = part {
            let who = if by_card { "card" } else { "processor" };
            tracing::info!(
                "kms: {}: shows {p} of the picture, made large by the {who}",
                out.label
            );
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

    fn set_mode(
        &self,
        fb: framebuffer::Handle,
        connector: connector::Handle,
        mode: Mode,
    ) -> Result<()> {
        self.card
            .set_crtc(self.crtc, Some(fb), (0, 0), &[connector], Some(mode))
            .context("setting the mode (is another process the DRM master?)")
    }

    /// The mode set with buffers of the size of `part`, which the card makes large (vstack#215). A
    /// mode set takes no buffer smaller than the mode, so a black one of its size goes first; the
    /// page flips after this keep the plane's rectangles and change only the buffer.
    fn show_part(
        &mut self,
        format: OutFormat,
        part: Part,
        plane: plane::Handle,
        connector: connector::Handle,
        mode: Mode,
    ) -> Result<()> {
        let (w, h) = mode.size();
        let (w, h) = (u32::from(w), u32::from(h));
        let black = self.new_buffer(w, h, format)?;
        (self.width, self.height) = (part.width as usize, part.height as usize);
        let shown = self.make_buffers(format).and_then(|()| {
            self.set_mode(black.fb, connector, mode)?;
            // the source rectangle is in 16.16 fixed point
            self.card
                .set_plane(
                    plane,
                    self.crtc,
                    Some(self.fb(0)?),
                    0,
                    (0, 0, w, h),
                    (0, 0, part.width << 16, part.height << 16),
                )
                .with_context(|| format!("making {part} large on the card"))
        });
        self.free(black);
        shown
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
        for b in std::mem::take(buffers) {
            self.free(b);
        }
    }

    fn free(&self, b: OutBuffer) {
        drop(b.map);
        let _ = self.card.destroy_framebuffer(b.fb);
        let _ = self.card.destroy_dumb_buffer(b.db);
    }

    /// A dumb buffer of this size, mapped once for its life and cleared (black: Y 16, U/V 128 for
    /// YUV), with its framebuffer.
    fn new_buffer(&self, w: u32, h: u32, format: OutFormat) -> Result<OutBuffer> {
        let db = self
            .card
            .create_dumb_buffer((w, h), format.fourcc(), format.bpp())
            .context("creating a dumb buffer")?;
        // DRM_IOCTL_MODE_MAP_DUMB gives the offset to mmap; the kernel sized the buffer at
        // least pitch x height (its pitch, our height).
        let len = db.pitch() as usize * h as usize;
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
            Ok((fb, map)) => Ok(OutBuffer {
                db,
                fb,
                map: Mutex::new(map),
            }),
            Err(e) => {
                let _ = self.card.destroy_dumb_buffer(db);
                Err(e)
            }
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
                let Event::PageFlip(f) = ev else { continue };
                if f.crtc == self.crtc {
                    let at = instant_of(f.duration, monotonic(), std::time::Instant::now());
                    *self.refreshed.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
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

    /// One more dumb buffer in the output's format; its index. vstack#51: the picture's wait for
    /// the sound holds drawn buffers, so the drawer adds one when none is free (up to its pool's
    /// bound).
    fn add_buffer(&self) -> Result<usize> {
        let made = self.new_buffer(self.width as u32, self.height as u32, self.format)?;
        let mut buffers = self.buffers.write().unwrap_or_else(|e| e.into_inner());
        buffers.push(made);
        Ok(buffers.len() - 1)
    }

    /// The screen's part of it (vstack#215).
    fn shown<'a>(&self, fourcc: u32, pic: Picture<'a>) -> Picture<'a> {
        pic.part(fourcc, self.part)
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
            self.shown(fourcc, pic),
            self.format,
            map.bytes(),
            self.width,
            self.height,
            pitch,
            maps,
            rows,
        )
    }

    fn read(&self, idx: usize, kept: &mut Vec<u8>) -> bool {
        let buffers = self.buffers.read().unwrap_or_else(|e| e.into_inner());
        let Some(b) = buffers.get(idx) else {
            return false;
        };
        let mut map = b.map.lock().unwrap_or_else(|e| e.into_inner());
        kept.clear();
        kept.extend_from_slice(map.bytes());
        true
    }

    fn draw_aside(
        &self,
        fourcc: u32,
        pic: Picture<'_>,
        maps: &mut ColumnMaps,
        live: &mut Vec<u8>,
    ) -> bool {
        let bytes = self.buffer_bytes();
        live.resize(bytes, 0);
        let (w, h) = (self.width, self.height);
        let pic = self.shown(fourcc, pic);
        draw_frame(fourcc, pic, self.format, live, w, h, bytes / h, maps)
    }

    fn mix_rows(&self, idx: usize, rows: Range<usize>, fade: &Fade) -> bool {
        let buffers = self.buffers.read().unwrap_or_else(|e| e.into_inner());
        let Some(b) = buffers.get(idx) else {
            return false;
        };
        let mut map = b.map.lock().unwrap_or_else(|e| e.into_inner());
        mix_rows(fade, map.bytes(), b.db.pitch() as usize, rows)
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

    fn refresh(&self) -> Option<(Instant, Duration)> {
        let at = *self.refreshed.lock().unwrap_or_else(|e| e.into_inner());
        Some((at?, self.period))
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
