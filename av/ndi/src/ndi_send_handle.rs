//! The sound and the number of receivers of an [`NdiSender`](super::NdiSender), from any thread
//! (vstack#139). A picture's send blocks until NDI has taken it, and the sound must not wait for
//! that. The NDI docs (docs.ndi.video, ndi-send) sanction it: audio, video and metadata frames may
//! be sent "at any time, off any thread, and in any order".
//!
//! Only the destroy may not run next to another call. So the SDK's handle lies in a `RwLock`:
//! every call takes it for reading, none waits for another; a re-announce and the sender's drop
//! take it for writing.

use super::{
    send_port, NDIlib_audio_frame_v3_t, NDIlib_send_create_t, NDIlib_video_frame_v2_t, NdiLib,
    NdiSendOps, MAX_AUDIO_CHANNELS, MAX_AUDIO_FRAME_SAMPLES, MAX_AUDIO_SAMPLES,
    NDILIB_FOURCC_AUDIO_FLTP,
};
use anyhow::Result;
use std::ffi::{c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{
    Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError, TryLockResult,
};

/// The library and one SDK sender. The handle is null after a re-announce whose create failed,
/// and once the sender is dropped.
pub(super) struct SendInstance {
    pub(super) lib: NdiLib,
    sender: RwLock<*mut c_void>,
    /// 0 when it is not known.
    port: AtomicU16,
}

// SAFETY: the SDK takes the sends and the count from any thread (module doc); the destroy runs
// only under the write lock.
unsafe impl Send for SendInstance {}
unsafe impl Sync for SendInstance {}

impl SendInstance {
    pub(super) fn new(lib: NdiLib, sender: *mut c_void) -> Arc<Self> {
        Arc::new(Self {
            lib,
            sender: RwLock::new(sender),
            port: AtomicU16::new(0),
        })
    }

    pub(super) fn port(&self) -> Option<u16> {
        Some(self.port.load(Ordering::Relaxed)).filter(|p| *p != 0)
    }

    /// The handle for a call into the SDK. It stays valid while the guard lives.
    pub(super) fn shared(&self) -> RwLockReadGuard<'_, *mut c_void> {
        self.sender.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The handle for a destroy or a create, once every call in flight has ended.
    pub(super) fn exclusive(&self) -> RwLockWriteGuard<'_, *mut c_void> {
        self.sender.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`Self::shared`] for a caller that must not wait: `None` while the sender is being
    /// re-announced, and when there is none.
    fn live(&self) -> Option<RwLockReadGuard<'_, *mut c_void>> {
        let guard: TryLockResult<_> = self.sender.try_read();
        let guard = match guard {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        (!guard.is_null()).then_some(guard)
    }

    /// Blocks until NDI has taken the picture. The caller has seen a handle and is the only one
    /// who can take it away.
    pub(super) fn send_video(&self, frame: &NDIlib_video_frame_v2_t) {
        let sender = self.shared();
        unsafe { (self.lib.send_send_video_v2)(*sender, frame) };
    }

    /// Again and again while the sender lives, for the receivers that connected before its port was
    /// known (vstack#157).
    pub(super) fn keep_port_free(&self) {
        if let Some(port) = self.port() {
            send_port::reset_at_close(port);
        }
    }

    /// End the source on the network.
    pub(super) fn close(&self) {
        let mut sender = self.exclusive();
        if !sender.is_null() {
            self.send_destroy(*sender);
            *sender = ptr::null_mut();
        }
    }
}

impl NdiSendOps for SendInstance {
    fn send_create(&self, settings: &NDIlib_send_create_t) -> *mut c_void {
        // SAFETY: `settings` and the name it points to are the caller's and live through the call.
        let (sender, port) = send_port::created(|| unsafe { (self.lib.send_create)(settings) });
        let port = port.filter(|_| !sender.is_null());
        self.port.store(port.unwrap_or(0), Ordering::Relaxed);
        match port {
            Some(port) => tracing::info!("NDI sender: TCP port {port} (#155)"),
            None => tracing::warn!("NDI sender: its TCP port could not be told (#155)"),
        }
        sender
    }

    fn send_destroy(&self, sender: *mut c_void) {
        let _turn = send_port::turn();
        let port = self.port.swap(0, Ordering::Relaxed);
        if port != 0 {
            match send_port::reset(port) {
                Ok(n) => tracing::info!("NDI sender: {n} connections on port {port} ended (#155)"),
                Err(e) => tracing::warn!("NDI sender: port {port} may stay taken: {e} (#155)"),
            }
        }
        // SAFETY: a handle that `send_create` gave and nobody destroyed yet.
        unsafe { (self.lib.send_destroy)(sender) }
    }
}

/// Sound to send. The levels go out as they are, and a receiver of this crate gets
/// them back within NDI's own packing (a few thousandths of a percent).
#[derive(Debug, Clone, Copy)]
pub struct SentSound<'a> {
    pub sample_rate: u32,
    pub channels: u32,
    /// All samples of the first channel, then all of the second, and so on: the SDK's own layout,
    /// so nothing is copied here.
    pub planes: &'a [f32],
    /// The time of the first sample, in 100 ns units since the Unix epoch, as for a picture.
    pub timecode_100ns: i64,
}

impl SentSound<'_> {
    /// The SDK's frame over `planes`, or an error for a shape that a receiver of this crate
    /// refuses.
    fn frame(&self) -> Result<NDIlib_audio_frame_v3_t> {
        let channels = self.channels as usize;
        let sample_rate = c_int::try_from(self.sample_rate).unwrap_or(0);
        if sample_rate == 0
            || channels == 0
            || channels > MAX_AUDIO_CHANNELS
            || self.planes.is_empty()
            || !self.planes.len().is_multiple_of(channels)
            || self.planes.len() / channels > MAX_AUDIO_SAMPLES
            || self.planes.len() > MAX_AUDIO_FRAME_SAMPLES
        {
            anyhow::bail!(
                "NDI sound not sendable: {} samples in {} channels at {} Hz",
                self.planes.len(),
                self.channels,
                self.sample_rate
            );
        }
        let samples = self.planes.len() / channels;
        Ok(NDIlib_audio_frame_v3_t {
            sample_rate,
            no_channels: channels as c_int,
            no_samples: samples as c_int,
            timecode: self.timecode_100ns,
            fourcc: NDILIB_FOURCC_AUDIO_FLTP,
            // the SDK only reads it: the send takes the frame as const
            p_data: self.planes.as_ptr().cast_mut().cast(),
            channel_stride_in_bytes: (samples * size_of::<f32>()) as c_int,
            p_metadata: ptr::null(),
            timestamp: 0,
        })
    }
}

/// Sends the sound of an [`NdiSender`](super::NdiSender) and counts its receivers, from any
/// thread. Cheap to clone.
#[derive(Clone)]
pub struct NdiSendHandle {
    instance: Arc<SendInstance>,
}

impl NdiSendHandle {
    pub(super) fn new(instance: Arc<SendInstance>) -> Self {
        Self { instance }
    }

    /// Send `sound`; it never waits for a picture. `false` when it was left out, as a picture is:
    /// the sender is being re-announced, or is gone.
    pub fn send_sound(&self, sound: &SentSound) -> Result<bool> {
        let frame = sound.frame()?;
        let Some(sender) = self.instance.live() else {
            return Ok(false);
        };
        unsafe { (self.instance.lib.send_send_audio_v3)(*sender, &frame) };
        Ok(true)
    }

    /// How many receivers are connected now, without waiting. 0 while the sender is being
    /// re-announced: that disconnects them.
    pub fn receivers(&self) -> u32 {
        let Some(sender) = self.instance.live() else {
            return 0;
        };
        let count = unsafe { (self.instance.lib.send_get_no_connections)(*sender, 0) };
        u32::try_from(count).unwrap_or(0)
    }
}
