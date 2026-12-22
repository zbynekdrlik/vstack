//! The shared memory: one page the writer writes and the readers map read-only. The pictures are
//! not in it, they stay on the card.
//!
//! The two sides are two processes, so every field is an atomic.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

use rustix::fs::{
    fcntl_add_seals, fcntl_get_seals, fstat, ftruncate, memfd_create, MemfdFlags, SealFlags,
};
use rustix::mm::{MapFlags, ProtFlags};

use crate::ShareError;

/// "VSTKSHR\1" as the header and the answer start.
pub(crate) const MAGIC: u64 = u64::from_le_bytes(*b"VSTKSHR\x01");
/// Changes with the layout or the meaning of a field, here or in the answer.
pub(crate) const VERSION: u32 = 1;
const PAGE: usize = 4096;
/// Larger than any picture a card shares; a header that says more is not ours.
const MAX_SIDE: u32 = 16_384;

/// One slot is written, one is the newest, and one is what a reader took just before.
pub const MIN_SLOTS: usize = 3;
pub const MAX_SLOTS: usize = 8;

/// What a pixel is. How the planes lie in the card's memory is the writer's to say in its
/// [`crate::Handout::blob`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum PixelFormat {
    /// 4:2:2, 8 bit.
    Yuv422 = 1,
    /// 4:2:0, 8 bit.
    Yuv420 = 2,
    /// 4:4:4, 8 bit.
    Yuv444 = 3,
    /// RGBA, 8 bit.
    Rgba = 4,
}

impl PixelFormat {
    fn from_code(code: u32) -> Option<Self> {
        [Self::Yuv422, Self::Yuv420, Self::Yuv444, Self::Rgba]
            .into_iter()
            .find(|f| *f as u32 == code)
    }
}

/// What every picture of a share is. It holds as long as the writer lives: another size is a new
/// writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareSpec {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    /// How many pictures the writer goes round, [`MIN_SLOTS`] to [`MAX_SLOTS`].
    pub slots: usize,
}

impl ShareSpec {
    pub(crate) fn check(&self) -> Result<(), ShareError> {
        let side = |n: u32| (1..=MAX_SIDE).contains(&n);
        if !side(self.width) || !side(self.height) {
            return Err(ShareError::BadSpec("a side of the picture is out of range"));
        }
        if !(MIN_SLOTS..=MAX_SLOTS).contains(&self.slots) {
            return Err(ShareError::BadSpec("a share has 3 to 8 slots"));
        }
        Ok(())
    }
}

/// One slot. The rest of it belongs to the generation; see [`crate::slots`].
#[repr(C, align(64))]
#[derive(Debug)]
pub(crate) struct SlotHeader {
    /// 0 while the slot is written, then a value no other picture of this writer has.
    pub generation: AtomicU64,
    /// The picture's running number.
    pub number: AtomicU64,
    pub grid_ns: AtomicI64,
    /// The writer's timeline semaphore has this value once the card has finished the picture.
    pub timeline_value: AtomicU64,
}

/// The number of the newest picture offered, 0 = none yet. On its own cache line.
#[repr(C, align(64))]
#[derive(Debug)]
pub(crate) struct Offered(pub AtomicU64);

/// The page.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct Header {
    pub magic: AtomicU64,
    pub version: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub format: AtomicU32,
    /// How many of `slots` are in use.
    pub slot_count: AtomicU32,
    pub offered: Offered,
    pub slots: [SlotHeader; MAX_SLOTS],
}

const _: () = assert!(std::mem::size_of::<Header>() <= PAGE);

/// A shared mapping of the header's page, unmapped on drop.
#[derive(Debug)]
pub(crate) struct HeaderMap(NonNull<Header>);

// SAFETY: plain memory that is only reached as `&Header`, and every field of that is an atomic.
unsafe impl Send for HeaderMap {}
// SAFETY: as above.
unsafe impl Sync for HeaderMap {}

impl HeaderMap {
    /// Map the first page of `fd`, shared. `write` only before the file is sealed.
    ///
    /// # Safety
    /// The file has at least a page and can never shrink: a touch past its end is a SIGBUS.
    unsafe fn new(fd: BorrowedFd<'_>, write: bool) -> std::io::Result<Self> {
        let prot = if write {
            ProtFlags::READ | ProtFlags::WRITE
        } else {
            ProtFlags::READ
        };
        // SAFETY: a fresh mapping at an address the kernel picks.
        let p =
            unsafe { rustix::mm::mmap(std::ptr::null_mut(), PAGE, prot, MapFlags::SHARED, fd, 0)? };
        NonNull::new(p.cast())
            .map(Self)
            .ok_or_else(|| std::io::Error::other("mmap returned a null address"))
    }

    pub fn header(&self) -> &Header {
        // SAFETY: page-aligned, a page long, mapped until Drop, and every field is an atomic.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for HeaderMap {
    fn drop(&mut self) {
        // SAFETY: exactly the range `new` mapped, unmapped once; no borrow outlives `self`.
        if let Err(e) = unsafe { rustix::mm::munmap(self.0.as_ptr().cast(), PAGE) } {
            tracing::warn!("card share: munmap: {e}");
        }
    }
}

/// The writer's header: the memfd for the readers and the only writable mapping of it. The seals
/// keep a reader from resizing it, which would kill the writer with SIGBUS, and from writing to it.
pub(crate) fn create(spec: &ShareSpec) -> Result<(OwnedFd, HeaderMap), ShareError> {
    spec.check()?;
    let fd = memfd_create(
        "vstack-share",
        MemfdFlags::CLOEXEC
            .union(MemfdFlags::ALLOW_SEALING)
            .union(MemfdFlags::NOEXEC_SEAL),
    )?;
    ftruncate(&fd, PAGE as u64)?;
    // SAFETY: the file is a page long, nobody else has it yet, and the seal below keeps its size.
    let map = unsafe { HeaderMap::new(fd.as_fd(), true)? };
    let h = map.header();
    h.magic.store(MAGIC, Ordering::Relaxed);
    h.version.store(VERSION, Ordering::Relaxed);
    h.width.store(spec.width, Ordering::Relaxed);
    h.height.store(spec.height, Ordering::Relaxed);
    h.format.store(spec.format as u32, Ordering::Relaxed);
    h.slot_count.store(spec.slots as u32, Ordering::Relaxed);
    // FUTURE_WRITE after the mapping above: that one stays writable, no other can be made
    fcntl_add_seals(
        &fd,
        SealFlags::SHRINK
            .union(SealFlags::GROW)
            .union(SealFlags::FUTURE_WRITE)
            .union(SealFlags::SEAL),
    )?;
    Ok((fd, map))
}

/// Map a writer's header, after checking that it cannot shrink under the mapping and is what this
/// version of the crate lays out.
pub(crate) fn open(fd: &OwnedFd) -> Result<(HeaderMap, ShareSpec), ShareError> {
    // a descriptor that knows no seals is no memfd
    let seals = fcntl_get_seals(fd).unwrap_or(SealFlags::empty());
    if !seals.contains(SealFlags::SHRINK) {
        return Err(ShareError::NotAShare("the header can shrink"));
    }
    if fstat(fd)?.st_size < PAGE as i64 {
        return Err(ShareError::NotAShare("the header is too small"));
    }
    // SAFETY: at least a page long and sealed against shrinking, both checked above.
    let map = unsafe { HeaderMap::new(fd.as_fd(), false)? };
    let h = map.header();
    if h.magic.load(Ordering::Relaxed) != MAGIC {
        return Err(ShareError::NotAShare("no header"));
    }
    let writer = h.version.load(Ordering::Relaxed);
    if writer != VERSION {
        return Err(ShareError::Version {
            writer,
            reader: VERSION,
        });
    }
    let spec = ShareSpec {
        width: h.width.load(Ordering::Relaxed),
        height: h.height.load(Ordering::Relaxed),
        format: PixelFormat::from_code(h.format.load(Ordering::Relaxed))
            .ok_or(ShareError::NotAShare("an unknown pixel format"))?,
        slots: h.slot_count.load(Ordering::Relaxed) as usize,
    };
    spec.check()?;
    Ok((map, spec))
}

#[cfg(test)]
#[path = "header_tests.rs"]
mod tests;
