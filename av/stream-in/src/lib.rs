//! Pictures in over NDI, for a program on Windows or Linux (vstack#233, for wall-bridge).
//!
//! [`Live`] gives a source as a texture of wgpu, as `spout-in` does it for a program on the same
//! computer, and the drawing thread waits for nothing:
//!
//! ```no_run
//! # #[cfg(feature = "card")]
//! # fn show(card: &gpu_card::Card, draw: impl Fn(gpu_card::wgpu::Texture)) -> Result<(), Box<dyn std::error::Error>> {
//! let (ndi, _) = ndi_in::start(None)?;
//! let mut receiver = ndi_in::Receiver::new(card, &ndi);
//! let mut live = receiver.follow("CAM1 (usb)")?;
//! let mut trouble = None;
//! loop {
//!     // It is said as long as it lasts, and can be over at the next look.
//!     let now = live.look().err().map(|why| why.to_string());
//!     if now.is_some() && now != trouble {
//!         eprintln!("{now:?}");
//!         trouble = now;
//!     }
//!     if let Some(picture) = live.newest() {
//!         draw(picture);
//!     }
//! }
//! # }
//! # fn main() {}
//! ```
//!
//! [`Line`] is the same source without a card, for a thread that may wait a few milliseconds: a small
//! version of it for a page, for example. [`Sources`] says who is there.
//!
//! # By whose clock
//!
//! NDI's own FrameSync chooses the picture, by the pace at which it is asked. `Live` asks it once for
//! each look, on a thread of its own, because nstack unpacks the picture in the thread that asks: 0.7 ms
//! for one of 1920 x 1080, 4.6 ms for one of 3840 x 2160, and now and then many times that (measured on
//! 1.1.2027). Two things follow for the one who draws:
//!
//! - **Look once for each picture that is drawn.** Then a source of the same rate moves evenly, also when
//!   its pictures come a little early or late.
//! - **A look finds what the look before it asked for.** So a picture is on the screen one drawing after
//!   it was chosen. And whoever begins to show a source that was looked at only now and then looks at
//!   it one drawing earlier, or its first picture is as old as the last look.
//!
//! A source that is looked at seldom costs the network and little else: what nobody asks for is not
//! unpacked.
//!
//! # Colours
//!
//! They come as NDI sends them, mostly UYVY, and the card makes red, green and blue of them: by BT.709
//! with black at 16 and white at 235, whatever the size. nstack and the closed library both send even the
//! small pictures so. A point that covers only a part has its colours multiplied by that in a texture,
//! and as they are in [`Taken::rgba`].
//!
//! # Where NDI may not appear
//!
//! A computer that is in Dante's network too may say nothing of NDI there. nstack keeps away from the
//! networks in `NSTACK_KEEP_OFF`, which the program sets before [`start`], and that holds for
//! everything here as it does for the streams of `ndi-stream`. The closed library has no such setting.
//!
//! # The end
//!
//! To end a line of NDI takes up to half a second. [`Live`] leaves that to its thread, and the
//! [`Receiver`] waits for these threads when the program lets go of it, near its own end. A [`Line`] ends
//! where it is dropped. Each of them, and [`Sources`], keeps the library open, so a program that wants to
//! start it anew lets go of all of them first.

mod colours;
mod line;
#[cfg(feature = "card")]
mod live;
mod sources;

/// The one of the public part of this crate.
#[cfg(feature = "card")]
pub use gpu_card;
pub use line::{Form, Line, LineError, Size, Taken};
#[cfg(feature = "card")]
pub use live::{Live, LiveError, Receiver, Seen};
/// What [`start`] gives is of this version of `grafton_ndi`. It opens the library, the same for the
/// streams of `ndi-stream` and for what comes in.
pub use ndi_stream::{NdiError, grafton_ndi, start};
pub use sources::{Sources, SourcesError};
