//! The frame tap (vstack#114): the camera's newest frames for one other process on the same box.
//! vcapture holds the grabber and publishes; autofocus reads. Neither a dead, a stopped nor a
//! misbehaving reader can hold the capture thread.
//!
//! **Transport.** The [`Publisher`] listens on a unix socket. A reader that connects gets a memfd
//! with three frame slots, and then a one-byte message for each new frame. The open connection is
//! the attachment: without one, [`Publisher::offer`] is a single atomic load. When the reader dies,
//! the kernel closes its socket and the copying stops. One reader at a time. A thread of the
//! publisher's own does all of this: the capture thread shares no descriptor with a reader.
//!
//! **No lock.** Each slot carries a generation counter (a seqlock). The publisher writes the next
//! slot and never looks at the reader. The reader copies what it needs out of the newest slot and
//! then checks that the generation stands; at 30 fps a slot is reused 100 ms after it was
//! published. A lock in shared memory would stay locked for good when its holder is killed.
//!
//! **Sealed.** The memfd can neither be resized nor mapped writable after the publisher mapped it
//! (`F_SEAL_SHRINK | GROW | FUTURE_WRITE | SEAL`): a reader that could truncate it would kill the
//! capture program with SIGBUS.
//!
//! **What a frame is:** 8-bit luma of the grabber's YUYV picture, full size, no row padding, plus
//! [`FrameInfo`].
//!
//! ```no_run
//! # fn main() -> Result<(), frame_tap::TapError> {
//! use std::time::Duration;
//! let mut tap = frame_tap::TapReader::connect(frame_tap::DEFAULT_SOCKET)?;
//! let mut region = vec![0u8; 400 * 300];
//! loop {
//!     let Some(frame) = tap.next(Duration::from_millis(500))? else {
//!         continue; // no picture from the camera
//!     };
//!     match frame.copy_rect(760, 390, 400, 300, &mut region) {
//!         Ok(()) => { /* measure `region`, taken at frame.info().capture_mono_ns */ }
//!         Err(frame_tap::TapError::Overwritten) => continue, // too slow: take the next one
//!         Err(e) => return Err(e),
//!     }
//! }
//! # }
//! ```
//!
//! [`TapError::Closed`] means vcapture is gone or restarts: connect again after a pause (a second
//! is enough), the frame size may have changed.

#![cfg(target_os = "linux")]

mod error;
mod layout;
mod log_budget;
mod map;
mod publisher;
mod reader;
mod wire;

pub use error::TapError;
pub use publisher::{Offer, Publisher, SourceFrame};
pub use reader::{FrameInfo, TapFrame, TapReader};

/// Where vcapture listens.
pub const DEFAULT_SOCKET: &str = "/run/vcapture/frames.sock";

/// CLOCK_MONOTONIC in nanoseconds: the clock of [`FrameInfo::capture_mono_ns`] and
/// [`FrameInfo::publish_mono_ns`].
pub fn monotonic_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
