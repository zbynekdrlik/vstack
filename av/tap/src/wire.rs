//! What goes over the connection, all of it from the publisher: first one answer (a status, and
//! with "ok" the memfd), then a wake-up for each new frame. A reader sends nothing.
//!
//! The wake-up is a message and not an eventfd: each end of a connection has its own status flags,
//! and `MSG_DONTWAIT` is said with each send, so nothing a reader does makes the publisher wait.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::net::{
    recv, recvmsg, send, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};

use crate::layout::{MAGIC, VERSION};
use crate::TapError;

const LEN: usize = 16;
const OK: u32 = 0;
const BUSY: u32 = 1;

fn encode(status: u32) -> [u8; LEN] {
    let mut m = [0; LEN];
    m[..8].copy_from_slice(&MAGIC.to_ne_bytes());
    m[8..12].copy_from_slice(&VERSION.to_ne_bytes());
    m[12..].copy_from_slice(&status.to_ne_bytes());
    m
}

fn decode(m: &[u8]) -> Result<(), TapError> {
    if m.len() != LEN || m[..8] != MAGIC.to_ne_bytes() {
        return Err(TapError::NotATap("a foreign message"));
    }
    let word = |at: usize| u32::from_ne_bytes([m[at], m[at + 1], m[at + 2], m[at + 3]]);
    if word(8) != VERSION {
        return Err(TapError::Version {
            publisher: word(8),
            reader: VERSION,
        });
    }
    match word(12) {
        OK => Ok(()),
        BUSY => Err(TapError::Busy),
        _ => Err(TapError::NotATap("an unknown status")),
    }
}

/// Never waits, and a closed connection is an error, not a SIGPIPE.
const SEND: SendFlags = SendFlags::DONTWAIT.union(SendFlags::NOSIGNAL);

pub(crate) fn send_ok(conn: impl AsFd, frames: BorrowedFd<'_>) -> std::io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut fds = SendAncillaryBuffer::new(&mut space);
    let frames = [frames];
    if !fds.push(SendAncillaryMessage::ScmRights(&frames)) {
        return Err(std::io::Error::other("no room for the descriptor"));
    }
    sendmsg(conn, &[IoSlice::new(&encode(OK))], &mut fds, SEND)?;
    Ok(())
}

pub(crate) fn send_busy(conn: impl AsFd) -> std::io::Result<()> {
    send(conn, &encode(BUSY), SEND)?;
    Ok(())
}

/// A new frame is there. No error counts: a full connection holds wake-ups enough, and a closed
/// one shows in the next poll.
pub(crate) fn send_wake(conn: impl AsFd) {
    let _ = send(conn, &[1], SEND);
}

/// Take one waiting wake-up; [`TapError::Closed`] = there is none and none will come.
pub(crate) fn take_wake(conn: impl AsFd) -> Result<(), TapError> {
    match recv(conn, &mut [0u8; 1], RecvFlags::DONTWAIT) {
        Ok((_, 0)) | Err(rustix::io::Errno::CONNRESET) => Err(TapError::Closed),
        Ok(_) | Err(rustix::io::Errno::AGAIN) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Read the answer that waits on `conn`: the memfd.
pub(crate) fn receive(conn: impl AsFd) -> Result<OwnedFd, TapError> {
    // one byte more than the message, so a longer one shows
    let mut bytes = [0; LEN + 1];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let got = recvmsg(
        conn,
        &mut [IoSliceMut::new(&mut bytes)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if got.bytes == 0 {
        return Err(TapError::Closed);
    }
    decode(&bytes[..got.bytes])?;
    ancillary
        .drain()
        .find_map(|m| match m {
            RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
            _ => None,
        })
        .ok_or(TapError::NotATap("the descriptor is missing"))
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
