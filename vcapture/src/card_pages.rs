//! Pages of memory on a graphics card (DRM/KMS) and turning a monitor from one to the other at its
//! refresh: what the operator's monitor (vstack#178) and the test painter (`probe::kms`, #79) share.
//!
//! Device glue: it runs only on a card with a monitor. Which page is drawn, and when the card is
//! taken, is decided and tested in [`crate::operator_screen`].

use crate::operator_screen::Pages;
use crate::presenter_kind::order_drm_card_candidates;
use anyhow::{bail, Context, Result};
use drm::buffer::{Buffer, DrmFourcc};
use drm::control::{
    connector, crtc, dumbbuffer::DumbBuffer, framebuffer, Device as ControlDevice, Event, Mode,
    PageFlipFlags,
};
use drm::Device as DrmDevice;
use rig_core::mapping::Mapping;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsFd, AsRawFd, BorrowedFd};
use std::time::{Duration, Instant};

/// An opened `/dev/dri/cardN`.
pub struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}
impl DrmDevice for Card {}
impl ControlDevice for Card {}

impl Card {
    /// O_NONBLOCK, so that reading a flip that never comes returns instead of waiting for good
    /// ([`Card::wait_flips`]).
    pub fn open(path: &str) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .with_context(|| format!("open DRM device {path}"))?;
        Ok(Card(file))
    }

    /// Block until `flips` page flips are complete (each at its monitor's refresh), with a timeout
    /// so a stuck one surfaces as an error rather than hanging for good.
    ///
    /// The wait is one `poll` on the card up to the deadline (vstack#95: it was a 200 µs sleep and a
    /// read in turn, 3000-5000 wakeups a second).
    pub fn wait_flips(&self, flips: usize) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut done = 0;
        while done < flips {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("timed out waiting for DRM page-flip completion event");
            }
            let mut pfd = libc::pollfd {
                fd: self.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Round up: a sub-millisecond remainder must still wait, not spin.
            let ms = left.as_micros().div_ceil(1000) as libc::c_int;
            // SAFETY: one valid pollfd, for the length of the call.
            if unsafe { libc::poll(&mut pfd, 1, ms) } < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(anyhow::Error::from(e).context("poll the DRM card"));
            }
            if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                bail!("the DRM card reported poll events {:#x}", pfd.revents);
            }
            match self.receive_events() {
                Ok(events) => {
                    done += events.filter(|e| matches!(e, Event::PageFlip(_))).count();
                }
                // No event ready yet on the non-blocking fd: check the deadline again.
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(anyhow::Error::from(e).context("receive DRM events")),
            }
        }
        Ok(())
    }
}

/// One page: a dumb buffer, its framebuffer handle and its mapping, held for the page's life
/// (vstack#95: never a map and unmap per picture).
pub struct Page {
    db: DumbBuffer,
    pub fb: framebuffer::Handle,
    map: Mapping,
}

impl Page {
    /// A page of `width` x `height`, each byte `fill`.
    pub fn new(card: &Card, width: u32, height: u32, fill: u8) -> Result<Self> {
        let db = card
            .create_dumb_buffer((width, height), DrmFourcc::Xrgb8888, 32)
            .context("create dumb buffer")?;
        // From here, any failure must destroy `db` or it leaks (it is only wrapped in a Page,
        // whose teardown frees it, on success).
        let fb = match card.add_framebuffer(&db, 24, 32) {
            Ok(fb) => fb,
            Err(e) => {
                let _ = card.destroy_dumb_buffer(db);
                return Err(anyhow::Error::from(e).context("add framebuffer for dumb buffer"));
            }
        };
        // DRM_IOCTL_MODE_MAP_DUMB gives the offset to mmap; the kernel sized the buffer at
        // least pitch x height.
        let len = db.pitch() as usize * height as usize;
        let mapped = drm_ffi::mode::dumbbuffer::map(card.as_fd(), db.handle().into(), 0, 0)
            // SAFETY: the card's fd backs the whole buffer at that offset, and the page
            // unmaps it before the buffer is destroyed.
            .and_then(|m| unsafe { Mapping::new(card.as_fd(), m.offset, len) });
        let mut map = match mapped {
            Ok(map) => map,
            Err(e) => {
                let _ = card.destroy_framebuffer(fb);
                let _ = card.destroy_dumb_buffer(db);
                return Err(anyhow::Error::from(e).context("map dumb buffer"));
            }
        };
        // so what shows before the first picture is not garbage
        map.bytes().fill(fill);
        Ok(Self { db, fb, map })
    }

    /// Its memory and its bytes per row.
    pub fn memory(&mut self) -> (&mut [u8], u32) {
        (self.map.bytes(), self.db.pitch())
    }

    /// Unmap the page, then destroy its framebuffer AND its backing dumb buffer (the GEM BO):
    /// `drm` 0.15's `DumbBuffer` has no `Drop`, so without this the ~8 MB of a 1080p page leak.
    pub fn destroy(self, card: &Card) {
        drop(self.map);
        let _ = card.destroy_framebuffer(self.fb);
        let _ = card.destroy_dumb_buffer(self.db);
    }
}

/// A monitor output as the kernel's console had it.
struct Output {
    /// The CRTC with its mode, and the console's framebuffer it read.
    was: crtc::Info,
    mode: Mode,
    connectors: Vec<connector::Handle>,
}

/// The outputs the kernel's console drives, taken over in the modes it set, and given back on drop.
/// So a monitor's mode stays the kernel's choice (`video=1920x1080@60` on its command line), and a
/// box with two monitors shows the picture on both, as the console does.
pub struct CardPages {
    card: Card,
    outputs: Vec<Output>,
    /// Both pages; emptied only by `Drop`.
    pages: Vec<Page>,
    /// The monitors read these pages, no longer the console's.
    on: bool,
    /// The outputs that have not turned to the last page yet.
    turning: usize,
    label: String,
}

impl CardPages {
    /// Take the first card whose monitors the console drives, for a picture of `picture` pixels.
    pub fn take_over(picture: (u32, u32)) -> Result<Self> {
        let entries: Vec<String> = std::fs::read_dir("/dev/dri")
            .context("read /dev/dri")?
            .filter_map(|e| e.ok())
            .map(|e| e.path().to_string_lossy().into_owned())
            .collect();
        let mut refused = Vec::new();
        for path in order_drm_card_candidates(&entries) {
            match Self::of_card(&path, picture) {
                Ok(taken) => return Ok(taken),
                Err(e) => refused.push(format!("{path}: {e:#}")),
            }
        }
        if refused.is_empty() {
            bail!("no graphics card in /dev/dri");
        }
        bail!("{}", refused.join("; "))
    }

    fn of_card(path: &str, picture: (u32, u32)) -> Result<Self> {
        let card = Card::open(path)?;
        card.acquire_master_lock()
            .context("another program holds it")?;
        // from here on a failure drops it, and that gives everything back
        let mut taken = Self {
            card,
            outputs: Vec::new(),
            pages: Vec::new(),
            on: false,
            turning: 0,
            label: path.to_string(),
        };
        taken.read_outputs().context("read its outputs")?;
        if taken.outputs.is_empty() {
            bail!("the kernel's console drives no monitor on it");
        }
        // a page holds the picture and every monitor's whole mode
        let sizes = taken.outputs.iter().map(|o| o.mode.size());
        let (w, h) = sizes.fold(picture, |(w, h), (mw, mh)| {
            (w.max(mw.into()), h.max(mh.into()))
        });
        for _ in 0..2 {
            taken.pages.push(Page::new(&taken.card, w, h, 0)?);
        }
        Ok(taken)
    }

    fn read_outputs(&mut self) -> Result<()> {
        for &conn in self.card.resource_handles()?.connectors() {
            // unprobed: what the kernel knows and drives now
            let Ok(info) = self.card.get_connector(conn, false) else {
                continue;
            };
            let encoder = info.current_encoder().map(|e| self.card.get_encoder(e));
            let Some(crtc) = encoder.and_then(|e| e.ok()?.crtc()) else {
                continue;
            };
            let same = |o: &&mut Output| o.was.handle() == crtc;
            let mode = if let Some(output) = self.outputs.iter_mut().find(same) {
                output.connectors.push(conn);
                output.mode
            } else {
                let was = self.card.get_crtc(crtc)?;
                let Some(mode) = was.mode() else {
                    continue;
                };
                self.outputs.push(Output {
                    was,
                    mode,
                    connectors: vec![conn],
                });
                mode
            };
            let (w, h) = mode.size();
            self.label += &format!(", {info} {w}x{h}@{}", mode.vrefresh());
        }
        Ok(())
    }
}

impl Pages for CardPages {
    /// The wait is here, before the next drawing, and not after the turn: a picture that took half
    /// an interval to draw would else wait up to a whole refresh more before the next one is taken.
    fn page(&mut self, i: usize) -> Result<(&mut [u8], usize)> {
        self.card.wait_flips(self.turning)?;
        self.turning = 0;
        let (memory, pitch) = self.pages[i].memory();
        Ok((memory, pitch as usize))
    }

    fn turn_to(&mut self, i: usize) -> Result<()> {
        let fb = self.pages[i].fb;
        for o in &self.outputs {
            let crtc = o.was.handle();
            if self.on {
                self.card
                    .page_flip(crtc, fb, PageFlipFlags::EVENT, None)
                    .context("drmModePageFlip")?;
                self.turning += 1;
            } else {
                // the console's own mode, so the monitor sees only another picture
                self.card
                    .set_crtc(crtc, Some(fb), (0, 0), &o.connectors, Some(o.mode))
                    .context("set the CRTC's scanout")?;
            }
        }
        self.on = true;
        Ok(())
    }
}

/// The card and its monitors, for the log.
impl std::fmt::Display for CardPages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

impl Drop for CardPages {
    fn drop(&mut self) {
        // Not left to the kernel: it puts its console back only when the last program closes the card,
        // and until then the outputs would be off.
        for o in &self.outputs {
            let (was, mode) = (&o.was, Some(o.mode));
            let (crtc, fb, at) = (was.handle(), was.framebuffer(), was.position());
            if let Err(e) = self.card.set_crtc(crtc, fb, at, &o.connectors, mode) {
                tracing::warn!("preview: {crtc:?} was not given back to the console: {e}");
            }
        }
        for page in std::mem::take(&mut self.pages) {
            page.destroy(&self.card);
        }
        if let Err(e) = self.card.release_master_lock() {
            tracing::warn!("preview: release DRM master failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    /// vstack#95: no mmap, faults and munmap per picture (60 a second) beside the USB capture of the
    /// same box. A card is needed to run this, so the test reads the source: the one map is in
    /// `Page::new`, and neither user of the pages maps anything.
    #[test]
    fn each_page_is_mapped_once_for_its_life() {
        let src = include_str!("card_pages.rs");
        let code = &src[..src.find("mod tests {").expect("the tests module")];
        let painter = include_str!("probe/kms.rs");
        let painter = &painter[..painter.find("mod tests {").expect("the tests module")];
        for code in [code, painter] {
            assert!(
                !code.contains("map_dumb_buffer("),
                "drm's map borrows its buffer: it can only live for one frame"
            );
        }
        assert_eq!(painter.matches("Mapping").count(), 0);
        assert_eq!(code.matches("Mapping::new(").count(), 1, "one map");
        let at = |s: &str| code.find(s).unwrap_or_else(|| panic!("{s}"));
        let map = at("Mapping::new(");
        assert!(at("pub fn new(card") < map && map < at("pub fn memory("));
        let destroy = &code[at("pub fn destroy(")..];
        let unmap = destroy.find("drop(self.map)").expect("unmapped");
        let free = destroy.find("destroy_dumb_buffer(").expect("freed");
        assert!(unmap < free, "unmapped before the buffer goes");
    }
}
