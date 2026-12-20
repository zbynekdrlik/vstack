//! The one message a reader gets when it connects: a status, and with "ok" the two descriptors.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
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
    let _ = m;
    todo!()
}

/// Never waits: the socket is fresh, its buffer empty.
const SEND: SendFlags = SendFlags::DONTWAIT.union(SendFlags::NOSIGNAL);

pub(crate) fn send_ok(
    conn: impl AsFd,
    frames: BorrowedFd<'_>,
    event: BorrowedFd<'_>,
) -> std::io::Result<()> {
    let _ = (conn, frames, event);
    todo!()
}

pub(crate) fn send_busy(conn: impl AsFd) -> std::io::Result<()> {
    let _ = conn;
    todo!()
}

/// Read the message that waits on `conn`.
pub(crate) fn receive(conn: impl AsFd) -> Result<Handles, TapError> {
    let _ = conn;
    todo!()
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
