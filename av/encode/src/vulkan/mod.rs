//! The encoder on the card, through Vulkan Video. The program brings its own device, made with what
//! [`Requirements::of`] says; this module submits to two of its queues and to no other.
//!
//! **Making one:** [`EncodeDevice::new`] once for each Vulkan device, then a [`CardEncoder`] for each
//! stream. It comes with the [`Packets`] it writes, which another thread can take.
//!
//! **Another program's picture** (`card_share`): [`CardEncoder::encode_shared`]. It copies the picture
//! on the card, waits until the copy has finished and asks whether the picture still stood, so a
//! picture the writer has come round to never gets into the stream. The program still finds it with
//! [`card_share::vulkan::CardPictures::newest_finished`] and records no acquire of its own.
//!
//! **The program's own picture:** [`CardEncoder::encode`], for an image nobody else writes, or a copy
//! of a shared one that the program keeps to draw with. It hardly ever waits on the CPU for the
//! card, see there.
//!
//! **How a picture goes in.** Each step is on the card:
//!
//! | picture | on the copy queue | on the encode queue |
//! |---|---|---|
//! | Y and CbCr as the stream has them | each plane is copied into the encoder's image | encode |
//! | 4:2:2 for a 4:2:0 stream | CbCr is drawn at half the height into an image between, then as above | encode |
//! | 4:2:2 for a 4:4:4 stream | CbCr is drawn at twice the width into an image between, then as above | encode |
//! | RGBA | copied into an image between, then converted by the library's shader | encode |
//!
//! **A map beside the picture.** An H.264 [`Use::Broadcast`](crate::Use::Broadcast) can come with a map
//! that says for each square of 16x16 how coarse it may be, so that dark flat places get the bits they
//! need. A shader on the copy queue makes it from the picture's brightness. The card and the program's
//! device have to take it: [`Requirements::map_extensions`]. Without them the stream is as before.
//! [`CardEncoder::has_maps`] says whether it has come to that.
//!
//! **The library.** pixelforge writes the stream. None of its types is in this interface, so it can be
//! replaced. It is a copy in this repository, with a few changes (`vendor/PIXELFORGE.md`).
//!
//! **Tests.** What needs a card is in the test target `card`, which fails without one. CI has no card
//! and does not run it: run it by hand before a release that changes this module
//! (`.claude/rules/card-encode.md`).

mod config;
mod device;
mod encoder;
mod error;
mod image;
mod load;
mod map;
mod packets;

pub use card_share::vulkan::ash;
pub use device::{EncodeDevice, MapFeature, Requirements};
pub use encoder::{CardEncoder, OwnPicture, Submitted};
pub use error::EncodeError;
pub use packets::{Packet, Packets, MAX_WAITING};
