//! Whether a descriptor's number is still ours after a driver had it. Nothing here calls Vulkan.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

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

/// Device and inode would not do: every opening of `/dev/nvidiactl` has the same ones.
///
/// `false` also when the kernel does not answer (built without `kcmp`, or a sandbox forbids it).
/// Then a refused import leaves its descriptor behind, which shows as a rising count and at worst as
/// an error on a later opening. Closing on a guess could take another thread's file or socket away,
/// and that thread would go on with whatever gets the number next.
fn is_same_open_file(fd: RawFd, twin: &OwnedFd) -> bool {
    const KCMP_FILE: libc::c_long = 0; // linux/kcmp.h; libc has only the call's number
    let me = libc::c_long::from(std::process::id());
    let [ours, now] = [twin.as_raw_fd(), fd].map(libc::c_long::from);
    // SAFETY: the call takes numbers only and changes nothing; a closed descriptor is an error.
    unsafe { libc::syscall(libc::SYS_kcmp, me, me, KCMP_FILE, ours, now) == 0 }
}

#[cfg(test)]
#[path = "descriptor_tests.rs"]
mod tests;
