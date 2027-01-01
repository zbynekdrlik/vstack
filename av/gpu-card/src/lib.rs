//! A graphics card for a program that draws pictures for somebody else, not for a window: a stream,
//! another program, a file.
//!
//! ```text
//! let card = Card::open()?;                        or Card::wanted(..) for a certain one
//! let ring = Ring::new(&card, w, h);               the picture that is drawn into
//! let room = ring.room()?;                         None while every buffer is on its way
//! ring.send(encoder, room)? -> Drawn               the next picture can be drawn
//! drawn.wait()? -> Picture                         its points, on any thread
//! ```
//!
//! What is drawn is the matter of the program. It makes its pipelines with [`Open::device`], draws
//! into [`Ring::view`] and gives work to the card only through [`Ring::send`] and
//! [`Card::submit`], never to the queue itself.

#![forbid(unsafe_code)]

mod card;
mod ring;
mod still;

pub use card::{Card, Open, Wanted};
pub use png::EncodingError;
pub use ring::{Drawn, FORMAT, GpuError, PATIENCE, Picture, RING, Ring, Slot};
pub use still::Still;
/// The one that the public part of this crate is made with.
pub use wgpu;
