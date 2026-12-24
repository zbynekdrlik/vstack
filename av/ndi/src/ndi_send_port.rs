//! Which port a sender has, and that it lets go of it at once (vstack#155, from DistroAV's
//! `ndi-sender-port.cpp`, camera-box#1363).
//!
//! The SDK (6.3.2) binds a sender's listener without `SO_REUSEADDR` and ends its connections in the
//! orderly way. The side that ends first keeps each of them for a minute (TIME_WAIT), so the next
//! sender on the machine gets the next port, and a receiver that comes back by the port it remembers
//! gets another source. The SDK neither tells a sender's port nor takes one.
//!
//! These are the SDK's own sockets. Between the last look at one and its reset the SDK could close it
//! and its number could go to another socket of this process: then that one is made again.

use std::collections::BTreeSet;
use std::io;
use std::net::SocketAddr;
use std::ops::Range;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rustix::net::{sockopt, SocketType};

/// Where the SDK's senders listen. Its receivers have listeners of their own from 6960 on, and 5960
/// is one for the whole process.
const SENDERS: Range<u16> = 5961..6960;

/// Creates and destroys of senders come one after another. Else a new sender could get the port of one
/// that ends meanwhile, and that port would not be new.
static TURN: Mutex<()> = Mutex::new(());

/// Held while a sender is destroyed.
pub(super) fn turn() -> MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `create` gives, and the port on which this process listens since then. `None` when it cannot
/// be told: nothing or more than one is new.
pub(super) fn created<T>(create: impl FnOnce() -> T) -> (T, Option<u16>) {
    let _turn = turn();
    let before = listening();
    let made = create();
    let (Ok(before), Ok(after)) = (before, listening()) else {
        return (made, None);
    };
    let mut new = after.difference(&before);
    let port = new.next().filter(|_| new.next().is_none()).copied();
    if let Some(port) = port {
        reset_at_close(port);
    }
    (made, port)
}

/// Whoever closes a connection of this port resets it. When the program is killed that is the kernel
/// (vstack#157). A connection takes this over from the listener when it is made. One that was made
/// between the SDK's `listen` and this has it only when this is called again after it was accepted.
pub(super) fn reset_at_close(port: u16) {
    let done = each_socket(|fd| {
        // its port last, right before it is set: the number may be another socket's by now
        let has_it = sockopt::socket_linger(fd) == Ok(Some(Duration::ZERO));
        if !has_it && own_port(fd) == Some(port) {
            let _ = sockopt::set_socket_linger(fd, Some(Duration::ZERO));
        }
    });
    if let Err(e) = done {
        tracing::warn!("the sender's port {port} would stay taken if this program is killed: {e}");
    }
}

/// Lets nobody in on this port any more and ends all connections that were accepted on it, so that
/// none stays when the SDK closes them. Gives how many. The SDK's sender is to be destroyed next.
pub(super) fn reset(port: u16) -> io::Result<usize> {
    // First the listener: a receiver that is thrown out is back within a millisecond.
    each_socket(|fd| {
        if own_port(fd) == Some(port) && sockopt::socket_acceptconn(fd).unwrap_or(false) {
            let _ = rustix::net::shutdown(fd, rustix::net::Shutdown::Both);
        }
    })?;
    let mut ended = 0;
    each_socket(|fd| {
        if is_accepted(fd, port) {
            // for the SDK's close, should the kernel refuse the reset under a thread that waits
            let _ = sockopt::set_socket_linger(fd, Some(Duration::ZERO));
            // The SDK first shuts a connection down, which ends it in the orderly way whatever its
            // linger says. This ends it now and leaves the SDK a socket without a connection.
            if is_accepted(fd, port) && rustix::net::connect_unspec(fd).is_ok() {
                ended += 1;
            }
        }
    })?;
    Ok(ended)
}

fn listening() -> io::Result<BTreeSet<u16>> {
    let mut ports = BTreeSet::new();
    each_socket(|fd| {
        let listens = sockopt::socket_acceptconn(fd).unwrap_or(false);
        ports.extend(own_port(fd).filter(|p| listens && SENDERS.contains(p)));
    })?;
    Ok(ports)
}

fn is_accepted(fd: BorrowedFd<'_>, port: u16) -> bool {
    let connected = matches!(rustix::net::getpeername(fd), Ok(Some(_)));
    connected && own_port(fd) == Some(port)
}

fn own_port(fd: BorrowedFd<'_>) -> Option<u16> {
    let address = rustix::net::getsockname(fd).ok()?;
    Some(SocketAddr::try_from(address).ok()?.port())
}

/// Every stream socket that this process has now.
fn each_socket(mut look: impl FnMut(BorrowedFd<'_>)) -> io::Result<()> {
    for entry in std::fs::read_dir("/proc/self/fd")? {
        let number = entry?.file_name().to_string_lossy().parse::<RawFd>();
        let Ok(number) = number else {
            continue;
        };
        // SAFETY: the number was open a moment ago. If it is closed by now the calls fail with
        // EBADF, and if it is another file they look at that one (module doc).
        let fd = unsafe { BorrowedFd::borrow_raw(number) };
        if sockopt::socket_type(fd.as_fd()) == Ok(SocketType::STREAM) {
            look(fd);
        }
    }
    Ok(())
}
