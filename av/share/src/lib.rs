//! Pictures in graphics card memory for other programs on the same box (vstack#131). One writer
//! draws; several readers, running as other users, take the newest picture on the card, or every one
//! in its order.
//!
//! Without a feature this is the part that needs no card: the name, the socket, the shared header
//! and the rules of the slots. The card's memory and semaphores pass through it as descriptors and
//! bytes it does not look into ([`Handout`]). The feature `vulkan` adds the module `vulkan`, which
//! makes the pictures on the writer's card and opens them on the readers'.
//!
//! **Transport.** The [`ShareWriter`] listens on a unix socket under a fixed name ([`ShareName`]).
//! A reader that connects gets one answer: a small sealed memfd (the header), the writer's
//! descriptors and its bytes. Then it gets a one-byte message for each new picture. The open
//! connection is the attachment; [`ShareWriter::readers`] counts them. A thread of the writer's own
//! does all of this, so a reader that is slow, stopped, killed or silent, or that sends something,
//! costs only its own connection.
//!
//! **Trust.** Every member of the socket's group is trusted with the pictures. The header is sealed
//! against readers, but the card's memory and semaphore cannot be: a program that got them can write
//! into the pictures and signal the semaphore, and so spoil the share for the writer and for every
//! other reader. Give the group to programs that may do that, and to no others.
//!
//! **The writer never waits.** It goes round its slots and never looks at a reader. Each slot has a
//! generation, 0 while the slot is written; a reader sees by it that the writer came round.
//!
//! **The reader's rules.** A picture is committed when its work was handed to the card, which is
//! before the card has finished it. So for each picture, in this order:
//!
//! 1. Take it with [`ShareReader::newest`].
//! 2. See on the CPU, with a time limit, that the writer's timeline semaphore has reached
//!    [`Picture::timeline_value`]. Until then hand the card no work on this slot, also no work that
//!    waits for that value there: a writer that dies between its submit and its signal never
//!    reaches it, and the reader would hang with it. When the limit passes, drop the picture.
//!    (`vulkan::CardPictures::newest_finished` does 1 and 2.)
//! 3. Hand the card the work that reads the slot and wait until it has **finished** (its fence).
//! 4. Only now ask [`ShareReader::still_valid`]. Asked after the submit alone, it can say yes and
//!    the writer comes round while the copy still runs. When it says no, drop the result and take
//!    the newest picture.
//!
//! **Every picture, for a recorder.** The same rules with [`ShareReader::after`] in place of
//! [`ShareReader::newest`] (`vulkan::CardPictures::after_finished` does 1 and 2). When
//! [`ShareReader::still_valid`] says no, that picture is lost: ask again with the same number, and the
//! step to the next one counts it. A picture surely stands until `slots - 1` newer ones are offered;
//! from then on the writer can begin its slot at any time. So a reader that has to bear `n` newer
//! pictures, its copy included, needs `n + 2` slots, and asks the writer's program for them
//! ([`ShareSpec::slots`]): the [`MAX_SLOTS`] bear 6, which is 200 ms at 30 pictures a second and half
//! of it at 60. [`MIN_SLOTS`] is for readers of the newest picture. The writer's last pictures come
//! before its end: [`Event::Fresh`] first, [`Event::Down`] by the next call.
//!
//! A new writer has new memory. [`Reconnecting`] connects again by itself and says when it did.
//!
//! ```no_run
//! # fn main() -> Result<(), card_share::ShareError> {
//! use card_share::{Event, Reconnecting, ShareName};
//! use std::time::Duration;
//! let mut share = Reconnecting::new(ShareName::new("vswitcher/crew")?, Duration::from_millis(500));
//! loop {
//!     match share.wait(Duration::from_millis(100)) {
//!         Event::Connected => { /* import share.reader_mut()'s descriptors; forget the old ones */ }
//!         Event::Fresh => {
//!             let Some(reader) = share.reader() else { continue };
//!             let Some(picture) = reader.newest() else { continue };
//!             // the timeline on the CPU, the copy, its fence (rules 2 and 3), then:
//!             if reader.still_valid(&picture) { /* the copy is picture.number */ }
//!         }
//!         Event::Quiet => {}
//!         Event::Down(why) => eprintln!("{why}"),
//!     }
//! }
//! # }
//! ```

#![cfg(target_os = "linux")]

mod error;
mod header;
mod log_budget;
mod name;
mod reader;
mod reconnect;
mod server;
mod slots;
#[cfg(feature = "vulkan")]
pub mod vulkan;
mod wire;
mod writer;

pub use error::ShareError;
pub use header::{PixelFormat, ShareSpec, MAX_SLOTS, MIN_SLOTS};
pub use name::{ShareName, DEFAULT_BASE};
pub use reader::ShareReader;
pub use reconnect::{Event, Reconnecting};
pub use server::MAX_READERS;
pub use slots::{Picture, PictureInfo};
pub use wire::{Handout, MAX_BLOB, MAX_DESCRIPTORS};
pub use writer::ShareWriter;
