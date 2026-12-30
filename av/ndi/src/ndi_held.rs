//! Video frames the SDK lends out (vstack#51): a consumer draws straight from the SDK's buffer and
//! frees it when done, instead of an 8 MB copy and allocation per 1080p frame. The SDK receiver
//! instance is shared (`Arc`) by the receiver and every frame it lent out, so it is destroyed only
//! after the last held frame is freed: a reconnect while another thread still draws a frame stays
//! sound. The NDI docs (docs.ndi.video, recv) sanction both sides: capture "can safely be called
//! across many threads at once", and frames may be freed "on another thread".

use super::{
    bytes_per_pixel, NDIlib_video_frame_v2_recv_t, NdiLib, ReceivedFrame, MAX_VIDEO_HEIGHT,
    MAX_VIDEO_STRIDE, NDILIBD_FOURCC_UYVA, NDILIBD_FOURCC_UYVY,
};
use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

/// One SDK receiver instance: `recv_destroy`ed when the receiver and every frame it lent out are
/// gone.
pub(super) struct RecvInstance {
    pub(super) lib: Arc<NdiLib>,
    pub(super) ptr: *mut c_void,
}

// SAFETY: the SDK's receive calls take the instance from any thread (see the module doc).
unsafe impl Send for RecvInstance {}
unsafe impl Sync for RecvInstance {}

impl Drop for RecvInstance {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.lib.recv_destroy)(self.ptr) };
        }
    }
}

/// The bytes a captured video frame's header lets a reader take from `p_data` (stride x rows), or
/// 0 when it is unreadable: no data, a width, stride or height that is not positive, a row of
/// pixels wider than the stride ([`bytes_per_pixel`]: a consumer indexes by the width), or a
/// stride or height past the 8K limits ([`MAX_VIDEO_STRIDE`], [`MAX_VIDEO_HEIGHT`]). A corrupt
/// header must never send a read past the SDK's buffer.
fn readable_len(f: &NDIlib_video_frame_v2_recv_t) -> usize {
    let size = usize::try_from(f.line_stride_in_bytes)
        .ok()
        .zip(usize::try_from(f.yres).ok())
        .filter(|&(stride, rows)| stride <= MAX_VIDEO_STRIDE && rows <= MAX_VIDEO_HEIGHT)
        .map_or(0, |(stride, rows)| stride * rows);
    let row_fits = usize::try_from(f.xres)
        .ok()
        .zip(bytes_per_pixel(f.fourcc))
        .zip(usize::try_from(f.line_stride_in_bytes).ok())
        .is_some_and(|((w, bpp), stride)| w > 0 && w * bpp <= stride);
    if f.p_data.is_null() || !row_fits {
        0
    } else {
        size
    }
}

/// The function that takes back a frame of a frame sync, and that frame sync.
type BackToSync = (
    unsafe extern "C" fn(*mut c_void, *mut NDIlib_video_frame_v2_recv_t),
    *mut c_void,
);

/// A video frame still in the SDK's buffer, given back when dropped.
pub struct HeldVideo {
    recv: Arc<RecvInstance>,
    /// Where it goes back to; `None` is the receiver (`recv_free_video_v2`). A frame of a frame sync
    /// stays within [`super::FrameSync::look`].
    sync: Option<BackToSync>,
    frame: NDIlib_video_frame_v2_recv_t,
    len: usize,
}

// SAFETY: the frame's buffer is the SDK's until the free in Drop, which may run on any thread
// (module doc); nothing writes it while it is lent out, so shared reads are sound.
unsafe impl Send for HeldVideo {}
unsafe impl Sync for HeldVideo {}

impl HeldVideo {
    /// Hold `frame` from `recv`'s capture, or from that of its frame sync `sync`; an unreadable one
    /// ([`readable_len`]) is freed at once.
    pub(super) fn hold(
        recv: &Arc<RecvInstance>,
        frame: NDIlib_video_frame_v2_recv_t,
        sync: Option<BackToSync>,
    ) -> Option<Self> {
        let len = readable_len(&frame);
        let held = Self {
            recv: Arc::clone(recv),
            sync,
            frame,
            len,
        };
        if len == 0 {
            // freed by Drop, an empty frame too
            return None;
        }
        Some(held)
    }

    pub fn width(&self) -> u32 {
        self.frame.xres as u32
    }

    pub fn height(&self) -> u32 {
        self.frame.yres as u32
    }

    /// The form of [`Self::data`]. A picture with alpha (UYVA) begins with one that is UYVY, and only
    /// that one is lent.
    pub fn fourcc(&self) -> u32 {
        match self.frame.fourcc {
            NDILIBD_FOURCC_UYVA => NDILIBD_FOURCC_UYVY,
            other => other,
        }
    }

    pub fn stride(&self) -> u32 {
        self.frame.line_stride_in_bytes as u32
    }

    /// The NDI frame `timecode` (see [`ReceivedFrame::timecode_100ns`]).
    pub fn timecode_100ns(&self) -> i64 {
        self.frame.timecode
    }

    /// The SDK's `timestamp` (see [`super::ReceivedAudio::timestamp_100ns`]).
    pub fn timestamp_100ns(&self) -> i64 {
        self.frame.timestamp
    }

    /// When the sending machine handed the picture to NDI, by its own clock (100 ns units); the
    /// timecode when the SDK has no such moment.
    pub fn handed_over_100ns(&self) -> i64 {
        match self.timestamp_100ns() {
            0 | i64::MAX => self.timecode_100ns(),
            t => t,
        }
    }

    /// How long one picture lasts at the source's frame rate; zero when it names none.
    pub fn duration(&self) -> Duration {
        let (n, d) = (self.frame.frame_rate_n, self.frame.frame_rate_d);
        match (u64::try_from(n), u64::try_from(d)) {
            (Ok(n), Ok(d)) if n > 0 => Duration::from_nanos(d * 1_000_000_000 / n),
            _ => Duration::ZERO,
        }
    }

    /// The picture's bytes: stride x height, in the SDK's buffer.
    pub fn data(&self) -> &[u8] {
        // SAFETY: `hold` checked the header (non-null, sizes within the limits) and the buffer
        // stays the SDK's, unwritten, until Drop frees it.
        unsafe { std::slice::from_raw_parts(self.frame.p_data, self.len) }
    }

    /// A copy that outlives the SDK's buffer.
    pub fn to_frame(&self) -> ReceivedFrame {
        ReceivedFrame {
            width: self.width(),
            height: self.height(),
            fourcc: self.fourcc(),
            stride: self.stride(),
            data: self.data().to_vec(),
            timecode_100ns: self.timecode_100ns(),
        }
    }
}

impl Drop for HeldVideo {
    fn drop(&mut self) {
        // SAFETY: the frame came from there and was not freed yet.
        unsafe {
            match self.sync {
                Some((free, sync)) => free(sync, &mut self.frame),
                None => (self.recv.lib.recv_free_video_v2)(self.recv.ptr, &self.frame),
            }
        };
    }
}
