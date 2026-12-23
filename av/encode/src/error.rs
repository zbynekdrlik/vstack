use std::fmt;

use card_share::PixelFormat;

use crate::{Profile, HIGHEST_RATE, LARGEST_SIDE};

/// What is wrong with [`crate::Settings`], or with a change of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsError {
    /// A side of the picture is 0.
    NoSize { width: u32, height: u32 },
    /// A side of the picture is odd, and the colour has half of it: in the stream, or in a 4:2:2
    /// picture.
    OddSize { width: u32, height: u32 },
    /// A side of the picture is above [`LARGEST_SIDE`].
    TooLarge { width: u32, height: u32 },
    /// The card would write a 4:4:4 stream of this width with its colour sheared, and say nothing
    /// (driver 580.196.07, H.264 and H.265 alike). Widths 33 to 64 above a multiple of 64 are good,
    /// so 1280, 1920, 2560 and 3840 are.
    Sheared444 { width: u32 },
    /// The frame rate has a 0 in it.
    NoFrameRate,
    /// A bit rate of 0.
    NoRate,
    /// The bit rate is above the highest one of the settings. The stream's header names a level made
    /// for that one, so it cannot go up while the encoder runs.
    AboveHighest { rate: u32, highest: u32 },
    /// The highest bit rate is above [`HIGHEST_RATE`].
    AboveCard { highest: u32 },
    /// Such a picture does not go into such a stream.
    Refused {
        input: PixelFormat,
        profile: Profile,
    },
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("card encode: ")?;
        match self {
            SettingsError::NoSize { width, height } => {
                write!(f, "a picture of {width}x{height} is empty")
            }
            SettingsError::OddSize { width, height } => write!(
                f,
                "a side of {width}x{height} is odd, the colour has half of it"
            ),
            SettingsError::TooLarge { width, height } => {
                write!(f, "a side of {width}x{height} is above {LARGEST_SIDE}")
            }
            SettingsError::Sheared444 { width } => write!(
                f,
                "a card shears the colour of a 4:4:4 stream {width} wide, a multiple of 64 is good"
            ),
            SettingsError::NoFrameRate => f.write_str("a frame rate with a 0 in it"),
            SettingsError::NoRate => f.write_str("a bit rate of 0"),
            SettingsError::AboveHighest { rate, highest } => write!(
                f,
                "a bit rate of {rate} is above the highest one of the settings, {highest}"
            ),
            SettingsError::AboveCard { highest } => write!(
                f,
                "a highest bit rate of {highest} is above the {HIGHEST_RATE} a card writes"
            ),
            SettingsError::Refused { input, profile } => {
                write!(f, "a picture in {input:?} does not go into {profile:?}")
            }
        }
    }
}

impl std::error::Error for SettingsError {}
