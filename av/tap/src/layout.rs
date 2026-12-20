//! The shared memory: one header page, then three frames of luma, each on its own pages.
//!
//! The publisher and the reader are two processes, so every field one of them reads while the
//! other writes is an atomic. The pixels are plain bytes: they are only copied through raw
//! pointers, and a copy counts only when the slot's generation did not change around it.

use std::sync::atomic::{AtomicU32, AtomicU64};

/// "VSTKTAP\1" as the header starts.
pub(crate) const MAGIC: u64 = u64::from_le_bytes(*b"VSTKTAP\x01");
/// Changes with the layout or the meaning of a field.
pub(crate) const VERSION: u32 = 1;
/// At 30 fps a slot is written again 100 ms after it was published.
pub(crate) const SLOTS: usize = 3;
pub(crate) const PAGE: usize = 4096;
/// No camera picture is larger; a header that says so is not ours.
pub(crate) const MAX_SIDE: u32 = 8192;

/// [`SlotHeader::flags`]: the picture equals the previous captured one.
pub(crate) const FLAG_REPEAT: u64 = 1;

/// One frame's generation and metadata.
///
/// Frame `seq` (1, 2, 3, ...) goes to slot `(seq - 1) % SLOTS`. Its generation is 0 while it is
/// written and `seq` once it is complete. Numbers never come back, so a reader that finds the same
/// number before and after its copy has that frame.
#[repr(C, align(64))]
#[derive(Debug)]
pub(crate) struct SlotHeader {
    pub generation: AtomicU64,
    pub v4l2_sequence: AtomicU64,
    pub capture_mono_ns: AtomicU64,
    pub publish_mono_ns: AtomicU64,
    pub content_hash: AtomicU64,
    pub flags: AtomicU64,
}

/// The number of the newest complete frame, 0 = none yet. On its own cache line.
#[repr(C, align(64))]
#[derive(Debug)]
pub(crate) struct Published(pub AtomicU64);

/// The first page.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct Header {
    pub magic: AtomicU64,
    pub version: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub published: Published,
    pub slots: [SlotHeader; SLOTS],
}

const _: () = assert!(std::mem::size_of::<Header>() <= PAGE);

/// Where the pixels lie for one frame size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Geometry {
    pub width: usize,
    pub height: usize,
}

impl Geometry {
    /// `None` for an empty or absurd size.
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let side = |n: u32| (1..=MAX_SIDE).contains(&n).then_some(n as usize);
        Some(Self {
            width: side(width)?,
            height: side(height)?,
        })
    }

    /// The luma of one frame, in bytes.
    pub fn frame_len(&self) -> usize {
        self.width * self.height
    }

    /// Where slot `i`'s pixels start in the file.
    pub fn pixels_at(&self, slot: usize) -> usize {
        PAGE + slot * self.frame_len().next_multiple_of(PAGE)
    }

    /// The whole file.
    pub fn file_len(&self) -> usize {
        self.pixels_at(SLOTS)
    }
}

/// The slot frame `seq` lives in (`seq` counts from 1).
pub(crate) fn slot_of(seq: u64) -> usize {
    ((seq - 1) % SLOTS as u64) as usize
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
