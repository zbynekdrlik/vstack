use std::fmt;

use card_compute::Error;
use card_share::vulkan::CardError;
use pixelforge::PixelForgeError;

/// Why the decoding cannot begin or go on. Nothing that is wrong with a stream is an error, see
/// [`Damage`](crate::Damage).
#[derive(Debug)]
pub enum DecodeError {
    /// No card fits, or the card is lost or refuses work.
    Card(Error),
    /// The share could not be made or written.
    Share(CardError),
    /// What was asked for is not there.
    Unsupported(&'static str),
    /// The library that decodes met something that is no fault of the stream.
    Library(String),
    /// It gave an error before, and that was the end.
    Ended,
}

impl DecodeError {
    /// What the library says of the stream, or else the end.
    pub(crate) fn unless_of_the_stream(e: PixelForgeError) -> Result<String, Self> {
        match e {
            PixelForgeError::InvalidInput(why) => Ok(why),
            // This card does not decode such a stream, and another one may follow.
            PixelForgeError::NoSuitableDevice(why) => Ok(why),
            e => Err(e.into()),
        }
    }
}

impl From<PixelForgeError> for DecodeError {
    fn from(e: PixelForgeError) -> Self {
        match e {
            PixelForgeError::DeviceLost => Self::Card(Error::Lost),
            other => Self::Library(other.to_string()),
        }
    }
}

impl From<Error> for DecodeError {
    fn from(e: Error) -> Self {
        Self::Card(e)
    }
}

impl From<CardError> for DecodeError {
    fn from(e: CardError) -> Self {
        Self::Share(e)
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("card decode: ")?;
        match self {
            Self::Card(e) => e.fmt(f),
            Self::Share(e) => e.fmt(f),
            Self::Unsupported(what) => f.write_str(what),
            Self::Library(why) => write!(f, "the library: {why}"),
            Self::Ended => f.write_str("it ended with an error before"),
        }
    }
}

impl std::error::Error for DecodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Card(e) => Some(e),
            Self::Share(e) => Some(e),
            Self::Unsupported(_) | Self::Library(_) | Self::Ended => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;

    use super::*;

    #[test]
    fn a_fault_of_the_stream_is_told_from_the_end() {
        let of = DecodeError::unless_of_the_stream;
        let why = of(PixelForgeError::InvalidInput("cut".into()));
        assert_eq!(why.expect("the stream's"), "cut");
        let why = of(PixelForgeError::NoSuitableDevice("4:4:4".into()));
        assert_eq!(why.expect("the stream's"), "4:4:4");
        let lost = of(PixelForgeError::DeviceLost);
        assert!(matches!(lost, Err(DecodeError::Card(Error::Lost))));
        let refused = of(PixelForgeError::Vulkan {
            call: "vkQueueSubmit2",
            result: pfash::vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
        });
        let text = refused.expect_err("the end").to_string();
        assert!(
            text.starts_with("card decode: the library: vkQueueSubmit2"),
            "{text}"
        );
    }

    #[test]
    fn an_error_says_what_is_behind_it() {
        let lost = DecodeError::from(Error::Lost);
        assert_eq!(lost.to_string(), "card decode: the card is lost");
        assert!(lost.source().is_some());
        let share = DecodeError::from(CardError::OutdatedDrawing);
        assert_eq!(
            share.to_string(),
            format!("card decode: {}", CardError::OutdatedDrawing)
        );
        assert!(share.source().is_some());
        let what = DecodeError::Unsupported("so");
        assert_eq!(what.to_string(), "card decode: so");
        assert!(what.source().is_none());
        assert!(DecodeError::Ended.to_string().ends_with("before"));
    }
}
