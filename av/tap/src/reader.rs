//! autofocus' side.

use std::path::Path;
use std::time::Duration;

use crate::TapError;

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
pub struct TapReader {}

/// The newest frame, still in the shared memory.
#[derive(Debug)]
pub struct TapFrame<'a> {
    reader: &'a TapReader,
    info: FrameInfo,
}

impl TapReader {
    /// Attach to the publisher at `path`. Waits up to two seconds for its answer.
    pub fn connect(path: impl AsRef<Path>) -> Result<Self, TapError> {
        let _ = path;
        todo!()
    }

    pub fn width(&self) -> usize {
        todo!()
    }

    pub fn height(&self) -> usize {
        todo!()
    }

    /// The newest frame this reader has not had yet; waits for one up to `timeout` (`None` = no
    /// frame came). Frames published before the connection are never returned.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<TapFrame<'_>>, TapError> {
        let _ = timeout;
        todo!()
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
        let _ = (self.reader, x, y, w, h, dst);
        todo!()
    }
}
