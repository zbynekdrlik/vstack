//! The reader's side, without the card.

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::net::{connect, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

use crate::header::{self, HeaderMap, ShareSpec};
use crate::{slots, wire, Picture, ShareError, ShareName};

/// How long a connection waits for the writer's answer.
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(2);

/// Numbers this process's connections, so a picture is never taken for one of another writer.
static CONNECTIONS: AtomicU64 = AtomicU64::new(0);

/// A socket of the kind both ends use.
pub(crate) fn socket() -> rustix::io::Result<OwnedFd> {
    socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC.union(SocketFlags::NONBLOCK),
        None,
    )
}

/// A connection whose answer is not there yet.
#[derive(Debug)]
pub(crate) struct Asking {
    conn: OwnedFd,
    until: Instant,
}

impl Asking {
    pub fn open(name: &ShareName, within: Duration) -> Result<Self, ShareError> {
        let conn = socket()?;
        connect(&conn, &SocketAddrUnix::new(name.socket())?)?;
        let until = Instant::now() + within;
        Ok(Self { conn, until })
    }

    /// Whether the answer is there, waiting for it until `deadline` or the connection's own limit.
    /// `false` = `deadline` came first.
    pub fn wait(&self, deadline: Option<Instant>) -> Result<bool, ShareError> {
        let end = deadline.map_or(self.until, |d| d.min(self.until));
        if wait_for(&self.conn, Some(end))? {
            return Ok(true);
        }
        if Instant::now() >= self.until {
            return Err(ShareError::NoAnswer);
        }
        Ok(false)
    }

    /// The reader, once [`Asking::wait`] said the answer is there.
    pub fn finish(self) -> Result<ShareReader, ShareError> {
        let wire::Answer { header, handout } = wire::receive(&self.conn)?;
        let (map, spec) = header::open(&header)?;
        Ok(ShareReader {
            conn: self.conn,
            map,
            spec,
            descriptors: handout.descriptors,
            blob: handout.blob,
            id: CONNECTIONS.fetch_add(1, Ordering::Relaxed),
        })
    }
}

/// The reading end: one connection to a writer. The rules for using a picture are in the crate's
/// documentation.
#[derive(Debug)]
pub struct ShareReader {
    /// Open = connected. A message on it = a new picture.
    conn: OwnedFd,
    map: HeaderMap,
    spec: ShareSpec,
    descriptors: Vec<OwnedFd>,
    blob: Vec<u8>,
    /// Which of this process's connections it is.
    pub(crate) id: u64,
}

impl ShareReader {
    /// Connect to the writer of `name`. Waits up to two seconds for its answer.
    pub fn connect(name: &ShareName) -> Result<Self, ShareError> {
        let asking = Asking::open(name, ANSWER_WITHIN)?;
        asking.wait(None)?;
        asking.finish()
    }

    /// What the writer's pictures are.
    pub fn spec(&self) -> &ShareSpec {
        &self.spec
    }

    /// The writer's [`crate::Handout::blob`].
    pub fn blob(&self) -> &[u8] {
        &self.blob
    }

    /// The writer's [`crate::Handout::descriptors`], in its order. An import into the card takes
    /// them over, so they are given once; then the list is empty.
    pub fn take_descriptors(&mut self) -> Vec<OwnedFd> {
        std::mem::take(&mut self.descriptors)
    }

    /// Wait up to `timeout` for a wake-up; `false` = none came. A wake-up says that there was a new
    /// picture since the last call, which can be one [`ShareReader::newest`] has already given.
    ///
    /// [`ShareError::Closed`] = the writer is gone, said at once, or by the next call when a wake-up
    /// came before the end: its last pictures can still be read then. Only this call sees that: a reader
    /// that runs on a clock of its own calls it with a timeout of zero.
    pub fn wait(&mut self, timeout: Duration) -> Result<bool, ShareError> {
        self.wait_until(Instant::now().checked_add(timeout))
    }

    /// [`ShareReader::wait`] until `deadline`, `None` = no limit.
    pub(crate) fn wait_until(&mut self, deadline: Option<Instant>) -> Result<bool, ShareError> {
        let woken = wait_for(&self.conn, deadline)?;
        if woken {
            wire::take_wakes(&self.conn)?;
        }
        Ok(woken)
    }

    /// The number of the newest picture offered, 0 = none yet.
    pub fn offered(&self) -> u64 {
        self.map.header().offered.0.load(Ordering::Acquire)
    }

    /// The newest picture, the same one again while no newer is there. `None` = none yet, or the
    /// writer went round all its slots during the call: ask again. The card may still be at work on
    /// it, see [`Picture::timeline_value`].
    pub fn newest(&self) -> Option<Picture> {
        self.newest_finished(u64::MAX)
    }

    /// The newest picture the card has finished, when the writer's timeline semaphore has the value
    /// `reached` now, read on the CPU. It can be older than [`ShareReader::newest`], and needs no
    /// wait. `None` = none of the slots holds one.
    pub fn newest_finished(&self, reached: u64) -> Option<Picture> {
        slots::newest(self.map.header(), self.spec.slots, self.id, reached)
    }

    /// For a reader that needs every picture, such as a recorder: the oldest one above `number` that
    /// still stands. `None` = nothing new, or the writer went round all its slots during the call (a
    /// wake-up comes then). The caller gives the number of the last picture it has done with, and asks
    /// until `None` before it waits: one wake-up can stand for several pictures. The card may still be
    /// at work on the picture, see [`Picture::timeline_value`].
    ///
    /// A new connection starts from 0, or from [`ShareReader::offered`] to leave out what was there
    /// before. Its first step says nothing about losses, because the writer may have run for long; from
    /// then on a step of more than 1 says how many the caller was too late for.
    pub fn after(&self, number: u64) -> Option<Picture> {
        slots::after(self.map.header(), self.spec.slots, self.id, number)
    }

    /// Whether `picture`'s slot has held that picture until now. Ask it AFTER this reader's own work
    /// on the card has finished, not after it was submitted; `false` = drop the result. Always
    /// `false` for a picture of another connection.
    pub fn still_valid(&self, picture: &Picture) -> bool {
        slots::still_valid(self.map.header(), picture, self.id)
    }
}

/// Wait until something comes over `conn`; `false` = the deadline passed (`None` = no limit).
fn wait_for(conn: &OwnedFd, deadline: Option<Instant>) -> Result<bool, ShareError> {
    loop {
        // a time past the clock's range is no limit either
        let left = deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
            .and_then(|d| Timespec::try_from(d).ok());
        match poll(&mut [PollFd::new(conn, PollFlags::IN)], left.as_ref()) {
            Ok(n) => return Ok(n != 0),
            Err(rustix::io::Errno::INTR) => {} // a signal: wait for what is left
            Err(e) => return Err(e.into()),
        }
    }
}
