//! vcapture's side: the capture thread offers frames, a thread of its own serves the socket.

use std::path::Path;

/// One captured picture as the grabber delivered it.
#[derive(Debug, Clone, Copy)]
pub struct SourceFrame<'a> {
    /// Packed YUYV, `height` rows of `stride` bytes.
    pub yuyv: &'a [u8],
    pub stride: usize,
    pub v4l2_sequence: u32,
    pub capture_mono_ns: u64,
    pub repeat: bool,
    pub content_hash: u64,
}

/// What [`Publisher::offer`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Nobody is attached: nothing was copied.
    NoReader,
    /// The picture does not hold the frame size the tap was made for: nothing was copied.
    Malformed,
    /// Copied; the frame's number.
    Published(u64),
}

/// The publishing end. One per capture program.
#[derive(Debug)]
pub struct Publisher {}

impl Publisher {
    /// Make the shared memory for `width x height` and listen on `path` (its directory is made if
    /// missing, a socket a dead publisher left there is replaced). `gid`: the group that may
    /// connect beside the owner; `None` = the owner only.
    pub fn bind(
        path: impl AsRef<Path>,
        width: u32,
        height: u32,
        gid: Option<u32>,
    ) -> std::io::Result<Self> {
        let _ = (path, width, height, gid);
        todo!()
    }

    /// Whether a reader is attached.
    pub fn attached(&self) -> bool {
        todo!()
    }

    /// Put one frame into the tap. Never waits and never allocates; without a reader it is one
    /// atomic load.
    pub fn offer(&mut self, frame: &SourceFrame<'_>) -> Offer {
        let _ = frame;
        todo!()
    }
}
