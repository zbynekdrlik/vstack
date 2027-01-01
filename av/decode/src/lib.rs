//! H.264 decoded on the graphics card into a [`card_share`] share (vstack#229), for a program that
//! shows what comes back at the end of a way: streamer's final output in its page.
//!
//! ```no_run
//! use card_decode::{CardDecoder, Choice, Outcome};
//! use card_share::{PixelFormat, ShareName, ShareSpec, MIN_SLOTS};
//! # fn units() -> Vec<(Vec<u8>, Option<i64>)> { Vec::new() }
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let name = ShareName::new("streamer/final")?;
//! let spec = ShareSpec { width: 1920, height: 1080, format: PixelFormat::Yuv420, slots: MIN_SLOTS };
//! let mut decoder = CardDecoder::open(c"streamer-final", &Choice::Best, &name, &spec, None)?;
//! for (unit, due_ns) in units() {
//!     match decoder.decode(&unit, due_ns)? {
//!         Outcome::Whole | Outcome::NoPicture => {}
//!         Outcome::WaitsForKey => println!("no key picture yet"),
//!         Outcome::Damaged(damage) => println!("{damage:?}"),
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! **A unit** is one access unit of the stream in Annex B, with a start code in front of each of its
//! NAL units, as `card-encode` writes them. RTMP and MP4 have lengths there instead, which the
//! program replaces. Parameter sets can come in front of the key picture or alone
//! ([`Outcome::NoPicture`]).
//!
//! **No fault is hidden.** A stream that has lost something goes on as in a player: the picture is
//! made from what there is and shown, and the program is told of each one that is not as it was sent
//! ([`Damage`]), until the next key picture. What cannot be seen here:
//!
//! - *How many* pictures are missing: H.264 counts round a small circle and begins again at each key
//!   picture. So a whole turn that is missing is not seen, nor a key picture that is lost right
//!   after another. The times of the units tell both. In a stream that allows holes in its count,
//!   none is a fault.
//! - *Spoiled data on AMD's cards*: their driver says nothing of it
//!   ([`CardDecoder::finds_spoiled`]).
//! - *Every spoiled byte on NVIDIA's.* They find a unit of noise, or one of which half is gone. One
//!   that is cut to a few bytes, they can take for a whole one.
//!
//! **What is shown:** streams with 8 bits in 4:2:0, Baseline to High, in whole frames (their blocks
//! can be in fields), without scaling matrices of their own and cropped only at the right and the
//! bottom. Another one is [`Damage::Unreadable`], with the reason. The stream may change its size
//! at any key picture. The picture always fills the share, by the mean of the area that each new
//! sample covers. Colours are handed on as they are: for `card-encode`'s streams BT.709, limited
//! range.
//!
//! **Without delay.** [`CardDecoder::decode`] returns when the picture is offered. That holds for a
//! stream that says that it has no B pictures (`max_num_reorder_frames`), as those of `card-encode`
//! do. In another one a picture can come out up to 16 units later, those held back come out together
//! at the next key picture, and the last ones of a stream not at all.
//!
//! **The card.** It opens one for itself, and nothing in this interface is `unsafe`. Only the loss
//! of the card ends it ([`DecodeError`]). The library that decodes is pixelforge, a copy in this
//! repository with changes for this crate (`vendor/PIXELFORGE.md`).
//!
//! **Tests.** The size and what is said of a unit are tested everywhere, the size on the Vulkan of
//! the processor. What needs a card is in the test target `card`, which fails without one. CI has no
//! card and does not run it: run it by hand before a release that changes this crate
//! (`.claude/rules/card-decode.md`).

#![cfg(target_os = "linux")]

mod decoder;
mod error;
mod outcome;
mod scale;

pub use card_compute::Choice;
pub use decoder::CardDecoder;
pub use error::DecodeError;
pub use outcome::{Damage, Outcome};
