//! Whether a descriptor's number is still ours after a driver had it. Nothing here calls Vulkan.

use std::os::fd::{AsFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

/// Close `fd` when it is still the open file `twin` was duplicated from.
///
/// # Safety
/// If it is, nobody else owns the number `fd`.
pub(super) unsafe fn close_if_ours(fd: RawFd, twin: &OwnedFd) {
    if is_same_open_file(fd, twin) {
        // SAFETY: the number is open and the caller's alone.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }
}

fn is_same_open_file(fd: RawFd, twin: &OwnedFd) -> bool {
    let file = |fd: BorrowedFd<'_>| rustix::fs::fstat(fd).ok().map(|f| (f.st_dev, f.st_ino));
    // SAFETY: only looked at; a closed number is an answer too.
    let now = file(unsafe { BorrowedFd::borrow_raw(fd) });
    now.is_some() && now == file(twin.as_fd())
}

#[cfg(test)]
#[path = "descriptor_tests.rs"]
mod tests;
