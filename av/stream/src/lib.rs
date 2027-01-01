//! Pictures out over NDI, from a program on Windows or Linux (vstack#223, from wall-songs).
//!
//! [`Stream`] is the NDI source. [`Outbox`] is the thread that feeds it: the drawing thread hands
//! a picture over and goes on at once, however long the output takes. It is open for any kind of
//! work, a Spout sender as well.
//!
//! ```no_run
//! # fn next_picture() -> Vec<u8> { Vec::new() }
//! use ndi_stream::{Frame, Outbox, Stream};
//! use std::ops::ControlFlow;
//!
//! let stream = Stream::open("WALL", Some(5961), 60, None)?;
//! let outbox = Outbox::spawn("output", 2, move |rgba: Vec<u8>| {
//!     let frame = Frame { width: 2580, height: 360, stride: 2580 * 4, rgba: &rgba, solid: true };
//!     match stream.send(frame) {
//!         Ok(()) => ControlFlow::Continue(()),
//!         Err(_) => ControlFlow::Break(()),
//!     }
//! })?;
//! // For every picture; one that is refused is left out.
//! let _ = outbox.offer(next_picture());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! **A source that somebody receives for months says which port it wants.** A receiver that has
//! lost its source goes back to the port where it was, and takes whatever source it finds there
//! (measured with Resolume, wall-songs#23); only when there is none it looks for the name. So give
//! each such source of a computer a port of its own, one of [`ports::PORTS`], and always the same one.
//!
//! **Send each picture the same time after its moment.** NDI stamps a picture when it is sent, and a
//! receiver such as vdisplay shows it by that stamp. At 60 pictures a second sent as soon as they were
//! drawn, 1 to 12 ms after their moment, two came into the same refresh now and then, and vdisplay left
//! out 18 of 11,106. Sent always 8 ms after it, it left out none of 19,984 (measured by wall-bridge on
//! 1.1.2027, wall-bridge#69).
//!
//! The library is opened when the first stream opens, and it is the one that the program names,
//! nstack for example, or the installed NDI. Nothing of it is needed to build or to start a program.
//!
//! What a program makes beside its pictures with `grafton-ndi` itself, as a source that only points
//! to another one, begins with [`start`], and takes its turn and its port with [`ports`].

pub mod name;
mod notes;
mod outbox;
pub mod ports;
mod stream;

/// What [`start`] gives is of this version of it.
pub use grafton_ndi;
pub use outbox::{Outbox, Refused};
pub use stream::{Frame, NdiError, Stream, start};
