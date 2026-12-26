//! Pages of memory on a graphics card (DRM/KMS) and turning a monitor from one to the other at its
//! refresh: what the operator's monitor (vstack#178) and the test painter (`probe::kms`, #79) share.
//!
//! Device glue: it runs only on a card with a monitor.

use anyhow::{bail, Context, Result};
use drm::buffer::{Buffer, DrmFourcc};
use drm::control::{dumbbuffer::DumbBuffer, framebuffer, Device as ControlDevice, Event};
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
