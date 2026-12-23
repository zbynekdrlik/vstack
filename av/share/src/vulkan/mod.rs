//! The pictures on the card, through Vulkan. The program brings its own device ([`CardDevice`]);
//! this module makes the images and the timeline semaphore on it, or opens another program's. It
//! submits nothing and touches no queue: the program records and submits its own work.
//!
//! **What a slot is.** Each plane is an image of its own, optimal tiling, with memory of its own:
//!
//! | [`crate::PixelFormat`] | plane 0 | plane 1 |
//! |---|---|---|
//! | `Yuv422` | Y, `R8_UNORM`, w x h | CbCr, `R8G8_UNORM`, w/2 x h |
//! | `Yuv420` | Y, `R8_UNORM`, w x h | CbCr, `R8G8_UNORM`, w/2 x h/2 |
//! | `Yuv444` | Y, `R8_UNORM`, w x h | CbCr, `R8G8_UNORM`, w x h |
//! | `Rgba` | `R8G8B8A8_UNORM`, w x h | |
//!
//! Not one of Vulkan's multi-planar formats: those need a YCbCr sampler or a view per plane, and
//! not every program can take them (`wgpu` only with a feature). Cb is in R, Cr in G. The images can
//! be sampled, copied, used as storage and as colour attachments. The colour matrix and range are
//! for the two programs to agree on.
//!
//! **Layouts and queue families.** A slot is in `GENERAL` whenever another program may look at it,
//! and a reader never changes that.
//!
//! | who | records | what it does |
//! |---|---|---|
//! | writer, before it draws | [`CardWriter::record_begin`] | `UNDEFINED` to `GENERAL`: the old picture is dropped, so nothing has to be taken back from the readers |
//! | writer, after it drew | [`CardWriter::record_end`] | `GENERAL` stays; its queue family releases to `EXTERNAL` |
//! | each reader, before it reads | [`CardPictures::record_acquire`] | `GENERAL` stays; `EXTERNAL` to its queue family |
//! | each reader, after it read | nothing | the writer drops the contents anyway |
//!
//! Vulkan gives an exclusive image to one queue family at a time and pairs each acquire with one
//! release. It has no word for several readers at once, nor for one reader that acquires the same
//! picture twice. As no layout changes and readers only read, the acquires are cache work alone; the
//! tests run several readers together. The second case a reader avoids: it acquires each picture
//! once, copies it into an image of its own and draws from there, also when it redraws a picture that
//! stands still. The copy also cannot be drawn over by the writer.
//!
//! **Writer:** [`CardWriter::begin`], record [`CardWriter::record_begin`], the drawing and
//! [`CardWriter::record_end`], submit it so that it signals [`CardWriter::timeline`] with
//! [`Drawing::signal`], then [`CardWriter::commit`].
//!
//! **Reader:** [`CardPictures::open`] for each new connection (when it fails,
//! [`crate::Reconnecting::connect_again`] brings new descriptors); then [`CardPictures::newest_finished`],
//! or [`CardPictures::after_finished`] for every picture in its order,
//! record [`CardPictures::record_acquire`] and the reading, submit, wait for the own fence, and only
//! then [`crate::ShareReader::still_valid`]. No work of a reader waits for the writer's semaphore.
//!
//! **A web page's picture** from Chromium is not part of a share: the program that draws with it opens
//! it with [`DmaBufImage`] on its own device and copies it into an image of its own.
//!
//! **Tests.** What needs a card is in the test target `card`, which fails without one. CI has no
//! card and does not run it: run it by hand before a release that changes this module
//! (`.claude/rules/card-share.md`).

mod descriptor;
mod device;
mod dmabuf;
mod error;
mod image;
mod layout;
mod reader;
mod timeline;
mod writer;

pub use ash;
pub use device::{CardDevice, REQUIRED_EXTENSIONS};
pub use dmabuf::{DmaBuf, DmaBufImage, DMA_BUF_EXTENSIONS};
pub use error::CardError;
pub use image::Plane;
pub use layout::{shapes, CardIds, Shape};
pub use reader::CardPictures;
pub use writer::{CardWriter, Drawing};
