//! A file mapping held for its owner's life: how a DRM dumb buffer is drawn into without a map and
//! unmap per frame (vstack#51 vdisplay, vstack#95 the test painter). Linux only.

use std::os::fd::{AsRawFd, BorrowedFd};
use std::ptr::NonNull;

/// A shared read-write mapping of `len` bytes of a file at `offset`, unmapped on drop (vstack#51).
/// Each dumb buffer is mapped once for its whole life: mapping it per frame (drm 0.15's
/// `map_dumb_buffer`, whose `DumbMapping` borrows its buffer and so cannot be held beside it)
/// cost an mmap, the faults that fill it (~2000 on a memfd, measured on dev1) and a munmap with its
/// TLB shootdown per 1080p frame. That work is gone; it was not what took frames from camera-box's
/// USB capture on cam1 (vstack#51, v0.1.38: 0 faults, the loss stayed): memory traffic was.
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

/// Unmap `len` bytes at `ptr`.
///
/// # Safety
/// Exactly a range [`Mapping::new`] mapped, never touched again.
unsafe fn unmap(ptr: NonNull<u8>, len: usize) -> std::io::Result<()> {
    if libc::munmap(ptr.as_ptr().cast(), len) != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: exactly the range `new` mapped, unmapped once.
        if let Err(e) = unsafe { unmap(self.ptr, self.len) } {
            tracing::warn!("kms: unmapping a buffer: {e}");
        }
    }
}

#[cfg(test)]
#[path = "mapping_tests.rs"]
mod tests;
