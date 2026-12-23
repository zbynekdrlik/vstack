//! H.264 and H.265 written on the graphics card (vstack#131), from pictures that are on it already:
//! those of another program ([`card_share`]) or the program's own. Nothing of a picture comes to the
//! CPU; only the finished packets do.
//!
//! Without a feature this is the part that needs no card: the [`Settings`] with their check, which
//! picture goes into which [`Profile`], and the rules of the bit rate. The feature `vulkan` adds the
//! module `vulkan` with the encoder.
//!
//! **What goes in and what comes out.** A card writes 4:2:0 and 4:4:4, never 4:2:2:
//!
//! | picture | [`Profile::H264ConstrainedBaseline`], [`Profile::H264High`], [`Profile::H265Main`] | [`Profile::H264High444`], [`Profile::H265Main444`] |
//! |---|---|---|
//! | [`PixelFormat::Yuv420`] | as it is | refused |
//! | [`PixelFormat::Yuv422`] | two rows of the colour become one | each column of the colour becomes two |
//! | [`PixelFormat::Yuv444`] | refused | as it is |
//! | [`PixelFormat::Rgba`] | converted to BT.709, limited range | converted to BT.709, limited range |
//!
//! What is refused would lose colour without a word, or claim more than the picture has.
//!
//! **A 4:2:2 picture in a 4:4:4 stream keeps all of its colour.** Each sample is there twice, side by
//! side: whoever takes the even columns of the decoded colour has the picture's own again.
//!
//! A 4:4:4 stream has to have a good width, see [`SettingsError::Sheared444`].
//!
//! **Colour.** The stream says BT.709, limited range. A picture in Y and CbCr has to be that
//! already. The transparency of an RGBA picture is not looked at.
//!
//! **No picture waits for a later one:** there are no B pictures, so the packets come in the order of
//! the pictures, one for each.

#![cfg(target_os = "linux")]

mod error;
mod rate;
mod settings;
#[cfg(feature = "vulkan")]
pub mod vulkan;

pub use card_share::PixelFormat;
pub use error::SettingsError;
pub use rate::HIGHEST_RATE;
pub use settings::{Codec, FrameRate, Profile, Settings, Use, LARGEST_SIDE};
