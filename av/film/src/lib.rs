//! Video loops for backgrounds, in the codec DXV3 of Resolume, as they lie on the disk of the
//! songs PC.
//!
//! A picture of such a loop is a texture that the graphics card reads by itself (BC1, or BC3 with
//! transparency), packed once more so that the disk can follow. Here it is only unpacked: no
//! picture for the wall is ever decoded by the processor, and no other program or card decoder is
//! needed.

mod film;
mod movie;
mod player;
mod small;
#[cfg(test)]
mod tests;
mod unpack;
#[cfg(any(test, feature = "write"))]
pub mod write;

pub use film::{Facts, Film, Kind, Picture, is_photo};
pub use player::Player;
pub use small::Small;
