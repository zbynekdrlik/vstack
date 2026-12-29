//! Compute work on the graphics card, through Vulkan 1.3: opening a card, memory and images on it,
//! compute shaders, and lanes of work that do not wait for each other. It knows nothing of pictures
//! or mixing. It was vswitcher's (vstack#194).
//!
//! **Opening.** [`Card::open`] shows the application each card that fits its [`Choice`], and the
//! application says what it wants of it ([`Wants`]): the queue family and the lanes, queues for
//! others, extensions, features. So a card can be made that `card_share` and `card_encode` work on
//! too: ask `card_encode::vulkan::Requirements::of` with [`Found::instance`] and
//! [`Found::physical`], and make its `EncodeDevice` with [`Card::instance`], [`Card::physical`] and
//! [`Card::device`].
//!
//! **Making things.** A [`Kit`] makes buffers, images, commands and time stamps, a [`Pass`] a
//! compute shader with what it works on. A kit destroys all it made when it is dropped.
//!
//! **Work.** Each piece of work that is on the card at once has a place of its own: commands,
//! buffers, a place in the passes. For one picture:
//!
//! ```no_run
//! # use std::time::Duration;
//! # use card_compute::{ash::vk, point, Card, Error, Image, Job, Pass, DRAWING, UPLOADED};
//! # const PROGRAM: usize = 0;
//! # unsafe fn draw(card: &Card, commands: vk::CommandBuffer, pass: &Pass, planes: &[Image; 2],
//! #     encoder: vk::Semaphore, read: u64) -> Result<(), Error> {
//! let job = Job::begin(card, commands, None)?;
//! // ... copies of what came, recorded with `job.commands()` on `card.device()`
//! job.barrier(UPLOADED, DRAWING);
//! job.renew(planes, DRAWING);
//! pass.record(&job, 0, &[], [240, 135]);
//! // The encoder has read the picture that was in these images before.
//! let number = job.submit(PROGRAM, &[point(encoder, read)], &[])?;
//! // Another can wait for this on the card with `point(card.timeline(PROGRAM), number)`.
//! card.wait_for(PROGRAM, number, Duration::from_millis(10))?;
//! # Ok(()) }
//! ```
//!
//! **Letting go.** What the card may still use must not be destroyed. [`InUse`] waits for the card,
//! and when it hangs, leaves the waiting to a thread.
//!
//! **Tests.** An application's own can run on the Vulkan that computes on the processor
//! ([`Choice::Software`], Ubuntu's `mesa-vulkan-drivers`), as this crate's do. It forgives a
//! missing barrier and a wrong layout; Vulkan's validation layer does not
//! (`.claude/rules/card-compute.md`).

mod card;
mod choice;
mod clock;
mod error;
mod in_use;
mod job;
mod kit;
mod memory;
mod open;
mod pass;

pub use ash;
pub use card::{point, Card};
pub use choice::Choice;
pub use error::Error;
pub use in_use::InUse;
pub use job::{Access, Job, Stamps, DOWNLOADING, DRAWING, DRAWN, READING, UPLOADED, USING};
pub use kit::{Image, Kit};
pub use memory::Mapped;
pub use open::{Features, Found, Wants};
pub use pass::{Bound, Pass};
