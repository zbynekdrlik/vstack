//! One source of pictures on the genlock grid (vstack#192). It comes from vswitcher, which uses
//! it for its cameras.
//!
//! [`Source`] is a thread that receives the pictures of one sender and gives the one that belongs to a slot
//! ([`Source::take`]), or the last one again when that has not come. It opens its receiver anew when that is of
//! no use any more, and it counts what was lost on the way, what the sender did not send and what nobody read.
//! The application copies each picture to where it wants it (`keep`), so nothing here knows of a graphics card.
//!
//! What it receives from is an [`Origin`]. JPEG XS is here ([`JpegXs`]); an application can hand in another one.
//! [`Track`] and [`Ending`] stand by themselves, for pictures that come from a thread of the application.

mod ages;
mod ending;
mod jxs;
mod missing;
mod origin;
mod picture;
mod source;
mod track;

/// What this crate is used with, so that an application needs no other crate for it.
pub use camera_box_jxs::jxs_recv::ReceiverConfig;
pub use rig_core::slots::{Grid, Slot, Tick, Ticks};

pub use ending::Ending;
pub use jxs::{HalfSize, JpegXs};
pub use origin::{Arrivals, Arrived, Origin, Resends, Traffic, Volume};
pub use picture::{Decoded, Picture, Size};
pub use source::Source;
pub use track::{Counts, Signal, Track};
