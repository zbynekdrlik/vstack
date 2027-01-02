//! Whether somebody else has a file open. What is deleted while it is open gives no room.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;

/// Whether `file` is the only way to its content that anybody has open now, in any program of any
/// user. An error when the file system or the owner of the file does not let it be known.
///
/// The kernel gives a lease for writing only then. Whoever opens the file while the lease is there
/// makes the kernel send `SIGIO`, which ends a program that does not expect it.
pub(crate) fn is_alone(file: &File) -> io::Result<bool> {
    // SAFETY: the call takes a descriptor, which `file` keeps open meanwhile, and two numbers. It
    // touches no memory.
    let got = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLEASE, libc::F_WRLCK) };
    if got == 0 {
        return Ok(true);
    }
    match io::Error::last_os_error() {
        why if why.kind() == ErrorKind::WouldBlock => Ok(false),
        why => Err(why),
    }
}
