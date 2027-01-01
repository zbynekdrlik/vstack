//! Films in the codec DXV3 of Resolume (`.mov`), and photos (`.jpg`, `.png`), as pictures for a
//! graphics card.
//!
//! A picture of such a film is a texture that the card reads by itself (BC1, or BC3 with
//! transparency), packed once more so that the disk can follow. Here it is only unpacked: no
//! picture is ever decoded by the processor, and no other program or card decoder is needed.
//!
//! ```no_run
//! # fn main() -> Result<(), String> {
//! # let (path, started) = (std::path::Path::new("clouds.mov"), std::time::Instant::now());
//! // The canvas it is drawn on has so many points.
//! let mut player = film_source::Player::open(path, [1920, 1080])?;
//! // For every picture that is drawn:
//! if player.go(started.elapsed().as_secs_f64()) {
//!     let (facts, picture) = (player.facts(), player.picture());
//!     // `picture.words` go into a texture of the kind `facts.kind` and the size `facts.stored()`,
//!     // of which `facts.size` is to be seen.
//! }
//! # Ok(())
//! # }
//! ```
//!
//! - A [`Player`] reads ahead on a thread of its own, so whoever draws never waits for the disk. A
//!   [`Film`] gives any picture when it is asked for. [`Picture::small`] makes a small one of it, to
//!   choose a film by, without the card.
//! - A film goes round. One that is to stop at its end gets a time just before `Facts::seconds`,
//!   and its last picture stays.
//! - The sound of a film is not read.
//! - Of DXV3 only what Resolume calls "Normal Quality" is read, without alpha (BC1) and with it (BC3).
//!   "High Quality" is another packing. The example `scan` tells which files of a folder cannot be
//!   used and why. Nothing in a damaged file ends the program.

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
