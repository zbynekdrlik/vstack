//! vstack#114: the capture thread's side of the frame tap (`frame_tap`), through which another
//! process on the box (autofocus) gets the grabber's newest frames.
//!
//! **Which frames.** The half of the emitted frames JPEG XS does not take: the encoder is then
//! (nearly) done with its frame when the reader starts on this one, and the capture thread does
//! not convert for the encoder and copy for the tap on the same frame.
//!
//! **What it may cost.** Nothing without a reader but one atomic load. With one, a copy of the
//! luma (2 MB, its time is in the 5-s line and on video.json). A tap that cannot be made is a
//! warning: the capture goes on without it.

use std::path::Path;

use av_capture::capture::FrameInfo;
use frame_tap::Publisher;

use crate::cambox_video_stats::FrameTapWindow;

/// The group that may open `/dev/video*` may read the frames too.
pub const READER_GROUP: &str = "video";

/// What the emit gate found out about this picture's content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Content {
    /// `dupe_decimation::dupe_content_sig`'s hash; 0 = not computed (genlock off).
    pub hash: u64,
    /// Equal to the previous captured picture's.
    pub repeat: bool,
}

/// Whether the tap takes the emitted frame stamped `timecode_100ns`.
pub fn takes(timecode_100ns: i64, emit_fps: u32) -> bool {
    let _ = (timecode_100ns, emit_fps);
    todo!()
}

/// The id of group `name` in the text of `/etc/group`.
pub fn group_id(etc_group: &str, name: &str) -> Option<u32> {
    let _ = (etc_group, name);
    todo!()
}

/// The tap as the capture loop holds it.
#[derive(Debug)]
pub struct FrameTapFeed {
    publisher: Option<Publisher>,
    window: FrameTapWindow,
    copy_us_sum: u64,
}

impl FrameTapFeed {
    /// Open the tap for `width x height` at `socket`. Never fails: a capture without a tap is
    /// still a capture.
    pub fn start(socket: impl AsRef<Path>, width: u32, height: u32, gid: Option<u32>) -> Self {
        let _ = (socket, width, height, gid);
        todo!()
    }

    /// Capture thread: offer one emitted frame. Never waits.
    pub fn offer(
        &mut self,
        data: &[u8],
        info: &FrameInfo,
        timecode_100ns: i64,
        emit_fps: u32,
        content: Content,
    ) {
        let _ = (data, info, timecode_100ns, emit_fps, content);
        todo!()
    }

    /// The window since the last call, for video.json and the 5-s line.
    pub fn take_window(&mut self) -> FrameTapWindow {
        todo!()
    }
}

/// The journal's 5-s line; `None` while nobody is attached and nothing was copied.
pub fn window_line(w: &FrameTapWindow) -> Option<String> {
    let _ = w;
    todo!()
}
