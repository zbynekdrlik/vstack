//! The one message a reader gets when it connects: a status, and with "ok" the two descriptors.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};

use crate::layout::{MAGIC, VERSION};
use crate::TapError;

const LEN: usize = 16;
const OK: u32 = 0;
const BUSY: u32 = 1;

/// The memfd and the eventfd.
#[derive(Debug)]
pub(crate) struct Handles {
    pub frames: OwnedFd,
    pub event: OwnedFd,
}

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

/// Never waits: the socket is fresh, its buffer empty.
const SEND: SendFlags = SendFlags::DONTWAIT.union(SendFlags::NOSIGNAL);

pub(crate) fn send_ok(
    conn: impl AsFd,
    frames: BorrowedFd<'_>,
    event: BorrowedFd<'_>,
) -> std::io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut fds = SendAncillaryBuffer::new(&mut space);
    let both = [frames, event];
    if !fds.push(SendAncillaryMessage::ScmRights(&both)) {
        return Err(std::io::Error::other("no room for two descriptors"));
    }
    sendmsg(conn, &[IoSlice::new(&encode(OK))], &mut fds, SEND)?;
    Ok(())
}

pub(crate) fn send_busy(conn: impl AsFd) -> std::io::Result<()> {
    rustix::net::send(conn, &encode(BUSY), SEND)?;
    Ok(())
}

/// Read the message that waits on `conn`.
pub(crate) fn receive(conn: impl AsFd) -> Result<Handles, TapError> {
    // one byte more than the message, so a longer one shows
    let mut bytes = [0; LEN + 1];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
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
    let mut fds = ancillary.drain().flat_map(|m| match m {
        RecvAncillaryMessage::ScmRights(fds) => fds.collect::<Vec<_>>(),
        _ => Vec::new(),
    });
    match (fds.next(), fds.next()) {
        (Some(frames), Some(event)) => Ok(Handles { frames, event }),
        _ => Err(TapError::NotATap("the descriptors are missing")),
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
