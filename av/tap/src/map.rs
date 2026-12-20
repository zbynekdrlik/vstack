//! A shared mapping of the tap's memfd, unmapped on drop.
//!
//! Not `rig_core::mapping::Mapping`: that one owns its bytes and lends them as `&mut [u8]`. These
//! are shared with another process, so they are only reached through a raw pointer.

use std::os::fd::BorrowedFd;
use std::ptr::NonNull;

use rustix::mm::{MapFlags, ProtFlags};

use crate::layout::Header;

#[derive(Debug)]
pub(crate) struct Map {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: plain memory; what is shared with the other side is atomic or behind a generation.
unsafe impl Send for Map {}

impl Map {
    /// Map the first `len` bytes of `fd`, shared. `write` only before the file is sealed.
    ///
    /// # Safety
    /// The file has at least `len` bytes and can never shrink (a touch past its end is a SIGBUS),
    /// and `len` covers a [`Header`].
    pub unsafe fn new(fd: BorrowedFd<'_>, len: usize, write: bool) -> std::io::Result<Self> {
        let prot = if write {
            ProtFlags::READ | ProtFlags::WRITE
        } else {
            ProtFlags::READ
        };
        // SAFETY: a fresh mapping at an address the kernel picks.
        let p =
            unsafe { rustix::mm::mmap(std::ptr::null_mut(), len, prot, MapFlags::SHARED, fd, 0)? };
        let ptr = NonNull::new(p.cast::<u8>())
            .ok_or_else(|| std::io::Error::other("mmap returned a null address"))?;
        Ok(Self { ptr, len })
    }

    pub fn header(&self) -> &Header {
        // SAFETY: page-aligned, at least a header long (`new`'s contract), mapped until Drop, and
        // every field is an atomic.
        unsafe { self.ptr.cast::<Header>().as_ref() }
    }

    /// The byte at `offset`, valid for `len` bytes from there.
    pub fn at(&self, offset: usize, len: usize) -> *mut u8 {
        assert!(
            offset.checked_add(len).is_some_and(|end| end <= self.len),
            "outside the mapping"
        );
        // SAFETY: inside the mapping, checked above.
        unsafe { self.ptr.as_ptr().add(offset) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: exactly the range `new` mapped, unmapped once; no borrow outlives `self`.
        if let Err(e) = unsafe { rustix::mm::munmap(self.ptr.as_ptr().cast(), self.len) } {
            tracing::warn!("frame tap: munmap: {e}");
        }
    }
}
