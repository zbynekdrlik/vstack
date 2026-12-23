//! What goes over the connection, all of it from the writer: first one answer (a status, and with
//! "ok" the descriptors and the writer's bytes), then a wake-up for each new picture. A reader
//! sends nothing.
//!
//! The wake-up is a message and not an eventfd: each end of a connection has its own status flags,
//! and `MSG_DONTWAIT` is said with each send, so nothing a reader does makes the writer wait.

use std::io::{IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, OwnedFd};

use rustix::net::{
    recv, recvmsg, send, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags,
};

use crate::header::{MAGIC, VERSION};
use crate::ShareError;

/// The most bytes in [`Handout::blob`].
pub const MAX_BLOB: usize = 1024;
/// The most descriptors in [`Handout::descriptors`]: a memory and a semaphore for each of 8 slots,
/// twice over.
pub const MAX_DESCRIPTORS: usize = 32;

/// What each reader gets beside the header; this crate only passes it on.
///
/// Never a descriptor whose status flags matter to the writer, such as an eventfd it writes: they
/// are shared with every reader, and one that clears O_NONBLOCK can make the writer wait.
#[derive(Debug, Default)]
pub struct Handout {
    /// The card's memory and semaphores. A reader gets them in this order.
    pub descriptors: Vec<OwnedFd>,
    /// What a reader needs to use them (the device's UUIDs, sizes, offsets).
    pub blob: Vec<u8>,
}

impl Handout {
    pub(crate) fn check(&self) -> Result<(), ShareError> {
        if self.blob.len() > MAX_BLOB {
            return Err(ShareError::BlobTooLong(self.blob.len()));
        }
        if self.descriptors.len() > MAX_DESCRIPTORS {
            return Err(ShareError::TooManyDescriptors(self.descriptors.len()));
        }
        Ok(())
    }
}

/// The answer's fixed part: magic, version, status, the number of [`Handout::descriptors`].
const HEAD: usize = 20;
/// One byte more than the longest answer, so a longer one shows.
const ROOM: usize = 1045;
const _: () = assert!(ROOM == HEAD + MAX_BLOB + 1);
const OK: u32 = 0;
const FULL: u32 = 1;

fn encode(status: u32, descriptors: u32) -> [u8; HEAD] {
    let mut m = [0; HEAD];
    m[..8].copy_from_slice(&MAGIC.to_ne_bytes());
    m[8..12].copy_from_slice(&VERSION.to_ne_bytes());
    m[12..16].copy_from_slice(&status.to_ne_bytes());
    m[16..].copy_from_slice(&descriptors.to_ne_bytes());
    m
}

/// The number of descriptors and the blob of an "ok".
fn decode(m: &[u8]) -> Result<(usize, &[u8]), ShareError> {
    let word = |at: usize| Some(u32::from_ne_bytes(*m.get(at..)?.first_chunk()?));
    if !m.starts_with(&MAGIC.to_ne_bytes()) {
        return Err(ShareError::NotAShare("a foreign message"));
    }
    // before anything else: another version may have another length
    match word(8) {
        Some(VERSION) => {}
        Some(writer) => {
            return Err(ShareError::Version {
                writer,
                reader: VERSION,
            })
        }
        None => return Err(ShareError::NotAShare("a cut message")),
    }
    let (Some(status), Some(descriptors), Some(blob)) = (word(12), word(16), m.get(HEAD..)) else {
        return Err(ShareError::NotAShare("a cut message"));
    };
    match status {
        OK if blob.len() > MAX_BLOB => Err(ShareError::NotAShare("a message too long")),
        OK => Ok((descriptors as usize, blob)),
        FULL => Err(ShareError::Full),
        _ => Err(ShareError::NotAShare("an unknown status")),
    }
}

/// Never waits, and a closed connection is an error, not a SIGPIPE.
const SEND: SendFlags = SendFlags::DONTWAIT.union(SendFlags::NOSIGNAL);

pub(crate) fn send_ok(conn: impl AsFd, header: &OwnedFd, handout: &Handout) -> std::io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_DESCRIPTORS + 1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    let fds: Vec<_> = [header]
        .into_iter()
        .chain(&handout.descriptors)
        .map(AsFd::as_fd)
        .collect();
    if !ancillary.push(SendAncillaryMessage::ScmRights(&fds)) {
        return Err(std::io::Error::other("no room for the descriptors"));
    }
    let head = encode(OK, handout.descriptors.len() as u32);
    let message = [IoSlice::new(&head), IoSlice::new(&handout.blob)];
    sendmsg(conn, &message, &mut ancillary, SEND)?;
    Ok(())
}

pub(crate) fn send_full(conn: impl AsFd) -> std::io::Result<()> {
    send(conn, &encode(FULL, 0), SEND)?;
    Ok(())
}

/// A new picture is there. No error counts: a full connection holds wake-ups enough, and a closed
/// one shows in the next poll.
pub(crate) fn send_wake(conn: impl AsFd) {
    let _ = send(conn, &[1], SEND);
}

/// Take all the wake-ups that wait, so a reader that was slow does not run through old ones.
/// [`ShareError::Closed`] = the writer is gone. When wake-ups lay before its end, they count first
/// and the next call says it: the last pictures still stand.
pub(crate) fn take_wakes(conn: impl AsFd) -> Result<(), ShareError> {
    let mut woken = false;
    loop {
        match recv(conn.as_fd(), &mut [0u8; 1], RecvFlags::DONTWAIT) {
            Ok((_, 0)) if woken => return Ok(()),
            Ok((_, 0)) | Err(rustix::io::Errno::CONNRESET) => return Err(ShareError::Closed),
            Ok(_) => woken = true,
            Err(rustix::io::Errno::AGAIN) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
}

/// What an "ok" brings.
#[derive(Debug)]
pub(crate) struct Answer {
    pub header: OwnedFd,
    pub handout: Handout,
}

/// Read the answer that waits on `conn`.
pub(crate) fn receive(conn: impl AsFd) -> Result<Answer, ShareError> {
    let mut bytes = [0; ROOM];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_DESCRIPTORS + 1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let got = match recvmsg(
        conn,
        &mut [IoSliceMut::new(&mut bytes)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC,
    ) {
        // reset: the writer ended before it took the connection
        Err(rustix::io::Errno::CONNRESET) => 0,
        other => other?.bytes,
    };
    if got == 0 {
        return Err(ShareError::Closed);
    }
    let (count, blob) = decode(&bytes[..got])?;
    let mut fds = ancillary
        .drain()
        .filter_map(|m| match m {
            RecvAncillaryMessage::ScmRights(fds) => Some(fds),
            _ => None,
        })
        .flatten();
    let header = fds.next();
    let descriptors: Vec<OwnedFd> = fds.collect();
    match header {
        // the kernel leaves out what this process has no room for (RLIMIT_NOFILE)
        Some(header) if descriptors.len() == count => Ok(Answer {
            header,
            handout: Handout {
                descriptors,
                blob: blob.to_vec(),
            },
        }),
        _ => Err(ShareError::NotAShare("descriptors are missing")),
    }
}

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;
