//! autofocus' side.

use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{fence, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{fcntl_get_seals, fstat, SealFlags};
use rustix::net::{connect, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

use crate::layout::{slot_of, Geometry, FLAG_REPEAT, MAGIC, PAGE, VERSION};
use crate::map::Map;
use crate::{wire, TapError};

/// How long [`TapReader::connect`] waits for the publisher's answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(2);

/// What belongs to one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    /// +1 for each frame put into the tap: a step of more than one = this reader missed frames.
    pub frame_seq: u64,
    /// The driver's number of the buffer. The tap takes every second frame, so 2 is the usual
    /// step; a larger one = the host lost a frame.
    pub v4l2_sequence: u32,
    /// The V4L2 timestamp, CLOCK_MONOTONIC: when the frame's first USB packet arrived, about
    /// 16 ms before the whole frame was there.
    pub capture_mono_ns: u64,
    /// When the frame was complete in the tap, CLOCK_MONOTONIC.
    pub publish_mono_ns: u64,
    /// The picture equals the previous one the grabber delivered. With a camera that sends 25 or
    /// 30 pictures a second this can be true for every frame of the tap: to see whether the
    /// picture is new to YOU, compare [`FrameInfo::content_hash`] with the last frame you used.
    pub repeat: bool,
    /// The hash of 8 sampled rows; 0 = not computed. Equal hashes = the same picture sent again.
    pub content_hash: u64,
}

/// The reading end: one connection to the publisher.
#[derive(Debug)]
pub struct TapReader {
    /// Open = attached. The publisher never sends on it again: any event is its end.
    conn: OwnedFd,
    event: OwnedFd,
    map: Map,
    geometry: Geometry,
    /// The last frame returned, at first the last one published before the connection.
    seen: u64,
}

/// The newest frame, still in the shared memory.
#[derive(Debug)]
pub struct TapFrame<'a> {
    reader: &'a TapReader,
    info: FrameInfo,
}

impl TapReader {
    /// Attach to the publisher at `path`. Waits up to two seconds for its answer.
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, TapError> {
        let conn = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )?;
        connect(&conn, &SocketAddrUnix::new(path.as_ref())?)?;
        if !wait_for(
            &mut [PollFd::new(&conn, PollFlags::IN)],
            Some(Instant::now() + ANSWER_WITHIN),
        )? {
            return Err(TapError::NoAnswer);
        }
        let wire::Handles { frames, event } = wire::receive(&conn)?;
        let (map, geometry) = map_frames(&frames)?;
        let seen = map.header().published.0.load(Ordering::Acquire);
        Ok(Self {
            conn,
            event,
            map,
            geometry,
            seen,
        })
    }

    pub fn width(&self) -> usize {
        self.geometry.width
    }

    pub fn height(&self) -> usize {
        self.geometry.height
    }

    /// The newest frame this reader has not had yet; waits for one up to `timeout` (`None` = no
    /// frame came). Frames published before the connection are never returned.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<TapFrame<'_>>, TapError> {
        // None = past the clock's range: no limit
        let deadline = Instant::now().checked_add(timeout);
        let info = loop {
            if let Some(info) = self.newest() {
                break info;
            }
            let mut fds = [
                PollFd::new(&self.conn, PollFlags::IN),
                PollFd::new(&self.event, PollFlags::IN),
            ];
            if !wait_for(&mut fds, deadline)? {
                return Ok(None);
            }
            if !fds[0].revents().is_empty() {
                return Err(TapError::Closed);
            }
            // empties the counter; the frame it stands for may be one already seen
            let _ = rustix::io::read(&self.event, &mut [0; 8]);
        };
        self.seen = info.frame_seq;
        Ok(Some(TapFrame { reader: self, info }))
    }

    /// The newest complete frame after the last one seen.
    fn newest(&self) -> Option<FrameInfo> {
        let header = self.map.header();
        loop {
            let seq = header.published.0.load(Ordering::Acquire);
            if seq <= self.seen {
                return None;
            }
            let slot = &header.slots[slot_of(seq)];
            if slot.generation.load(Ordering::Acquire) == 2 * seq {
                let relaxed = Ordering::Relaxed;
                let info = FrameInfo {
                    frame_seq: seq,
                    v4l2_sequence: slot.v4l2_sequence.load(relaxed) as u32,
                    capture_mono_ns: slot.capture_mono_ns.load(relaxed),
                    publish_mono_ns: slot.publish_mono_ns.load(relaxed),
                    repeat: slot.flags.load(relaxed) & FLAG_REPEAT != 0,
                    content_hash: slot.content_hash.load(relaxed),
                };
                if self.stands(seq) {
                    return Some(info);
                }
            }
            // Three newer frames came since `published` was read: read it again.
        }
    }

    /// Whether everything read from frame `seq`'s slot until now was that frame's.
    fn stands(&self, seq: u64) -> bool {
        fence(Ordering::Acquire);
        let slot = &self.map.header().slots[slot_of(seq)];
        slot.generation.load(Ordering::Relaxed) == 2 * seq
    }
}

/// Wait until one of `fds` has an event; `false` = the deadline passed (`None` = no limit).
fn wait_for(fds: &mut [PollFd<'_>], deadline: Option<Instant>) -> Result<bool, TapError> {
    loop {
        // a time past the clock's range is no limit either
        let left = deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
            .and_then(|d| Timespec::try_from(d).ok());
        match poll(fds, left.as_ref()) {
            Ok(n) => return Ok(n > 0),
            Err(rustix::io::Errno::INTR) => {} // a signal: wait for what is left
            Err(e) => return Err(e.into()),
        }
    }
}

/// Map the publisher's memfd, after checking that it cannot shrink under the mapping and is what
/// this version of the crate lays out.
fn map_frames(frames: &OwnedFd) -> Result<(Map, Geometry), TapError> {
    if !fcntl_get_seals(frames)?.contains(SealFlags::SHRINK) {
        return Err(TapError::NotATap("the memory can shrink"));
    }
    let len = usize::try_from(fstat(frames)?.st_size).unwrap_or(0);
    if len < PAGE {
        return Err(TapError::NotATap("the memory is too small"));
    }
    // SAFETY: the file has this length and is sealed against shrinking; a page covers a header.
    let map = unsafe { Map::new(frames.as_fd(), len, false)? };
    let header = map.header();
    if header.magic.load(Ordering::Relaxed) != MAGIC {
        return Err(TapError::NotATap("no header"));
    }
    let publisher = header.version.load(Ordering::Relaxed);
    if publisher != VERSION {
        return Err(TapError::Version {
            publisher,
            reader: VERSION,
        });
    }
    let size = (
        header.width.load(Ordering::Relaxed),
        header.height.load(Ordering::Relaxed),
    );
    match Geometry::new(size.0, size.1) {
        Some(g) if g.file_len() == len => Ok((map, g)),
        _ => Err(TapError::NotATap(
            "the frame size does not match the memory",
        )),
    }
}

impl TapFrame<'_> {
    pub fn info(&self) -> &FrameInfo {
        &self.info
    }

    /// Copy the luma of the rectangle at (`x`, `y`) into `dst` (`w * h` bytes, row by row).
    /// After [`TapError::Overwritten`] `dst` holds a mix of two frames.
    pub fn copy_rect(
        &self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        dst: &mut [u8],
    ) -> Result<(), TapError> {
        let Geometry { width, height } = self.reader.geometry;
        let inside = |at: usize, n: usize, side: usize| {
            n > 0 && at.checked_add(n).is_some_and(|end| end <= side)
        };
        if !inside(x, w, width) || !inside(y, h, height) || dst.len() != w * h {
            return Err(TapError::BadRect);
        }
        let slot = self.reader.geometry.pixels_at(slot_of(self.info.frame_seq));
        for (row, out) in dst.chunks_exact_mut(w).enumerate() {
            let from = self.reader.map.at(slot + (y + row) * width + x, w);
            // SAFETY: `at` checked the source; `dst` is this process's own memory. The publisher
            // may write the source meanwhile: the copy then counts for nothing (below).
            unsafe { std::ptr::copy_nonoverlapping(from, out.as_mut_ptr(), w) };
        }
        if self.reader.stands(self.info.frame_seq) {
            Ok(())
        } else {
            Err(TapError::Overwritten)
        }
    }
}
