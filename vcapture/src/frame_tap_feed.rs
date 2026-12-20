//! vstack#114: the capture thread's side of the frame tap (`frame_tap`), through which another
//! process on the box (autofocus) gets the grabber's newest frames.
//!
//! **Which frames.** The emitted frames in the slots JPEG XS does not take: the encoder is then
//! (nearly) done with its frame when the reader starts on this one, and the capture thread does
//! not convert for the encoder and copy for the tap on the same frame. The one exception is a
//! frame JPEG XS takes to fill the slot of a captured picture that never came.
//!
//! **What it may cost.** Nothing without a reader but one atomic load. With one, a copy of the
//! luma (2 MB, its time is in the 5-s line and on video.json). A tap that cannot be made is a
//! warning: the capture goes on without it.

use std::path::Path;
use std::time::Instant;

use av_capture::capture::FrameInfo;
use frame_tap::{Offer, Publisher, SourceFrame};

use crate::cambox_video_stats::FrameTapWindow;
use crate::jxs_link::{on_jxs_grid, JXS_FPS};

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
    // at 30 fps or less JPEG XS takes every frame: there is no other half
    let shared = emit_fps != 0 && u64::from(emit_fps) <= JXS_FPS;
    shared || !on_jxs_grid(timecode_100ns, emit_fps)
}

/// The id of group `name` in the text of `/etc/group`.
pub fn group_id(etc_group: &str, name: &str) -> Option<u32> {
    // name:password:gid:members
    etc_group
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .find(|f| f.first() == Some(&name))
        .and_then(|f| f.get(2)?.parse().ok())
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
        let socket = socket.as_ref();
        // Off the capture core: there the thread that wakes the reader would run only when the
        // capture and the NDI send (both FIFO) leave it.
        let first = || crate::affinity::pin_off_capture_core("frame-tap");
        let publisher = match Publisher::bind_with(socket, width, height, gid, first) {
            Ok(p) => {
                tracing::info!(
                    "frame tap: {width}x{height} luma on {} for group {gid:?}",
                    socket.display()
                );
                Some(p)
            }
            Err(e) => {
                tracing::warn!(
                    "frame tap: {} not made, no local reader can attach: {e}",
                    socket.display()
                );
                None
            }
        };
        Self {
            publisher,
            window: FrameTapWindow::default(),
            copy_us_sum: 0,
        }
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
        let Some(tap) = self.publisher.as_mut().filter(|t| t.attached()) else {
            return;
        };
        if !takes(timecode_100ns, emit_fps) {
            return;
        }
        // the tap knows its size by the bytes alone: a wider frame of another shape would fit
        let (width, height) = tap.size();
        if &info.fourcc.repr != b"YUYV" || (info.width, info.height) != (width, height) {
            self.window.refused += 1;
            return;
        }
        let from = Instant::now();
        let offer = tap.offer(&SourceFrame {
            yuyv: data,
            stride: info.stride as usize,
            v4l2_sequence: info.sequence,
            capture_mono_ns: (info.capture_monotonic_100ns.max(0) as u64) * 100,
            repeat: content.repeat,
            content_hash: content.hash,
        });
        match offer {
            Offer::Published(_) => {
                let us = from.elapsed().as_micros() as u64;
                self.window.frames += 1;
                self.window.copy_us_max = self.window.copy_us_max.max(us);
                self.copy_us_sum += us;
            }
            Offer::Malformed => self.window.refused += 1,
            Offer::NoReader => {} // it left between the check above and here
        }
    }

    /// The window since the last call, for video.json and the 5-s line.
    pub fn take_window(&mut self) -> FrameTapWindow {
        let w = std::mem::take(&mut self.window);
        let sum = std::mem::take(&mut self.copy_us_sum);
        FrameTapWindow {
            listening: self.publisher.is_some(),
            attached: self.publisher.as_ref().is_some_and(Publisher::attached),
            copy_us_avg: sum.checked_div(w.frames).unwrap_or(0),
            ..w
        }
    }
}

/// The journal's 5-s line; `None` while nobody is attached and nothing was copied.
pub fn window_line(w: &FrameTapWindow) -> Option<String> {
    (w.attached || w.frames > 0 || w.refused > 0).then(|| {
        format!(
            "frame tap: frames={} refused={} copy_us_avg/max={}/{} attached={}",
            w.frames,
            w.refused,
            w.copy_us_avg,
            w.copy_us_max,
            u8::from(w.attached)
        )
    })
}
