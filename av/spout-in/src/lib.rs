//! Pictures of other programs on the same Windows computer, over Spout, as textures of wgpu. They never
//! leave the graphics card.
//!
//! ```no_run
//! # #[cfg(windows)]
//! # fn show(device: &wgpu::Device, draw: impl Fn(wgpu::Texture) -> wgpu::SubmissionIndex) -> Result<(), spout_in::LiveError> {
//! use spout_in::Live;
//! let mut live = Live::follow(device, "Arena - out1")?;
//! loop {
//!     live.look()?;
//!     if let Some(picture) = live.newest() {
//!         let work = draw(picture);
//!         live.used(work);
//!     }
//! }
//! # }
//! # fn main() {}
//! ```
//!
//! A sender puts its name into a list in shared memory, and beside it the handle of a texture on the
//! graphics card. `Live` opens that texture, copies what is in it, and says whether it is a new
//! picture. It looks at every point for that, on the card: Spout counts pictures only when the sender
//! allows it. The device of wgpu has to run on Direct3D 12, on the graphics card of the sender.
//!
//! What it learnt on the LED wall (zbynekdrlik/wall-bridge#20, #34, #60, #63):
//!
//! - The sender cannot write while the card copies its picture, or half of the next one is in it.
//! - A lock that somebody keeps for good is passed over after a second. A picture that is torn now and
//!   then is better than none.
//! - A texture that cannot be opened is tried again more and more seldom, because every attempt can
//!   cost memory on the card that never comes back.
//! - The last picture stays when the sender is gone. Whoever shows it decides for how long.
//!
//! On other systems there is no Spout, and the crate is empty.

#![deny(unsafe_code)]

// Rules that call nothing of Windows, so every system tests them.
#[cfg(any(windows, test))]
mod gate;
#[cfg(any(windows, test))]
mod refusal;
#[cfg(any(windows, test))]
mod slots;

#[cfg(windows)]
#[allow(unsafe_code)] // calls of Windows
mod win;

/// The textures are of this version of it.
#[cfg(windows)]
pub use wgpu;
#[cfg(windows)]
pub use win::{Live, LiveError, Seen};
