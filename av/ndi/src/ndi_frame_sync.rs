//! A receiver whose pictures are taken at the caller's own pace (vstack#205): for the one who wants
//! fewer than the source sends. The library keeps the picture there is, and with nstack those nobody
//! took are thrown away undecoded. [`NdiReceiver::capture_held_video`] at such a pace gives the oldest
//! picture of the queue.

use super::{
    HeldVideo, NDIlib_video_frame_v2_recv_t, NdiReceiver, RecvInstance,
    NDILIB_FRAME_FORMAT_TYPE_PROGRESSIVE,
};
use anyhow::{Context, Result};
use libloading::Library;
use std::ffi::{c_int, c_void};
use std::sync::Arc;

/// Processing.NDI.FrameSync.h.
#[derive(Clone, Copy)]
pub(super) struct FrameSyncFns {
    pub(super) create: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub(super) destroy: unsafe extern "C" fn(*mut c_void),
    pub(super) capture_video:
        unsafe extern "C" fn(*mut c_void, *mut NDIlib_video_frame_v2_recv_t, c_int),
    pub(super) free_video: unsafe extern "C" fn(*mut c_void, *mut NDIlib_video_frame_v2_recv_t),
}

impl FrameSyncFns {
    /// `None`: the library has not all of them. Everything else goes on without.
    pub(super) fn of(library: &Library) -> Option<Self> {
        // SAFETY: the names and types of the public header.
        unsafe {
            Some(Self {
                create: *library.get(b"NDIlib_framesync_create").ok()?,
                destroy: *library.get(b"NDIlib_framesync_destroy").ok()?,
                capture_video: *library.get(b"NDIlib_framesync_capture_video").ok()?,
                free_video: *library.get(b"NDIlib_framesync_free_video").ok()?,
            })
        }
    }
}

/// See the module's words. While it lives nothing comes from the receiver's own `capture*`.
pub struct FrameSync {
    fns: FrameSyncFns,
    ptr: *mut c_void,
    /// The timecode and timestamp of the last picture.
    last: Option<(i64, i64)>,
    /// Ends after the frame sync.
    recv: Arc<RecvInstance>,
}

impl NdiReceiver {
    /// Take this receiver's pictures at the caller's own pace from now on.
    pub fn frame_sync(&self) -> Result<FrameSync> {
        let fns = self.recv.lib.framesync;
        let fns = fns.context("the library has no NDIlib_framesync functions")?;
        // SAFETY: a live receiver, which `recv` keeps.
        let ptr = unsafe { (fns.create)(self.recv.ptr) };
        if ptr.is_null() {
            anyhow::bail!("no frame sync for NDI source '{}'", self.source_name);
        }
        Ok(FrameSync {
            fns,
            ptr,
            last: None,
            recv: Arc::clone(&self.recv),
        })
    }
}

impl FrameSync {
    /// Hand the picture there is to `see`, unless it is the one of the last look or none came yet.
    /// Never waits.
    pub fn look<R>(&mut self, see: impl FnOnce(&HeldVideo) -> R) -> Option<R> {
        // SAFETY: the C struct is plain numbers and pointers; all zero is its empty form.
        let mut frame: NDIlib_video_frame_v2_recv_t = unsafe { std::mem::zeroed() };
        // SAFETY: a live frame sync and one struct to fill.
        unsafe {
            (self.fns.capture_video)(self.ptr, &mut frame, NDILIB_FRAME_FORMAT_TYPE_PROGRESSIVE)
        };
        let back = (self.fns.free_video, self.ptr);
        let picture = HeldVideo::hold(&self.recv, frame, Some(back))?;
        let this = Some((picture.timecode_100ns(), picture.timestamp_100ns()));
        let new = self.last != this;
        self.last = this;
        new.then(|| see(&picture))
    }
}

impl Drop for FrameSync {
    fn drop(&mut self) {
        // SAFETY: made by `create`, and every picture was given back in `look`.
        unsafe { (self.fns.destroy)(self.ptr) };
    }
}
