//! What an encoder is made with.

use card_share::PixelFormat;

use crate::{SettingsError, HIGHEST_RATE};

/// The kind of stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
}

/// The codec's profile, which says also how much colour the stream has. All 8 bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// H.264 constrained baseline, 4:2:0: what every phone and browser decodes, and what WebRTC
    /// falls back to. It needs more bits than [`Profile::H264High`] for the same picture. The
    /// stream's `profile-level-id` starts with `42c0`, and its level is 4.1 (`29`) or higher also for
    /// a small picture.
    H264ConstrainedBaseline,
    /// H.264 High, 4:2:0.
    H264High,
    /// H.264 High 4:4:4 Predictive. Browsers and phones do not decode it.
    H264High444,
    /// H.265 Main, 4:2:0.
    H265Main,
    /// H.265 Main 4:4:4 (range extensions).
    H265Main444,
}

impl Profile {
    pub fn codec(self) -> Codec {
        match self {
            Profile::H264ConstrainedBaseline | Profile::H264High | Profile::H264High444 => {
                Codec::H264
            }
            Profile::H265Main | Profile::H265Main444 => Codec::H265,
        }
    }

    /// Whether the stream has colour for every pixel.
    pub fn is_444(self) -> bool {
        matches!(self, Profile::H264High444 | Profile::H265Main444)
    }
}

/// What the stream is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// Watched while it is made (WebRTC, an operator's picture): each packet as soon as it can be, a
    /// steady bit rate, and a key picture only when it is asked for. The line has to take a fifth of a
    /// second of the rate at once. A picture that needs many bits, as after a cut, is a rough one.
    Live,
    /// Sent to a server that passes it on to viewers some seconds behind: the steady bit rate of
    /// [`Use::Live`], and a key picture only when it is asked for, but the better pictures of
    /// [`Use::Record`], above all after a cut. For that the stream may be up to a second of its rate
    /// ahead (0.7 s measured), so whoever plays it has to hold a second of it back. When the rate
    /// goes down while it runs, it first pays back what it was ahead, with hardly a new bit: at a
    /// quarter of the rate up to four seconds (1.5 s measured, with hard pictures).
    ///
    /// The better pictures take the card longer: in H.264 13 ms for one of 3840x2160 on an RTX 2070
    /// SUPER, where [`Use::Live`] takes 8. So two such streams of 30 pictures a second, or one of 60, are
    /// all that one encoder of that card can do.
    ///
    /// **Dark flat places** are where a viewer sees blocks first. In H.264 such a place can get
    /// finer steps than the rest of the picture, which pays for them: on a concert's pictures at 42
    /// Mbit/s it was 0.5 to 0.7 dB better, and the rest as much worse. That needs more of the
    /// program's device, see `Requirements::map_extensions` in the module `vulkan`, and no RGBA
    /// pictures.
    Broadcast,
    /// Kept as a file: better pictures, a bit rate that follows them up to the highest one, and a
    /// key picture every 2 seconds to jump to. It takes the card the longest: 22 ms for the picture that
    /// [`Use::Broadcast`] writes in 13.
    Record,
}

/// Pictures a second as a fraction: 60/1, or 60000/1001.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRate {
    pub pictures: u32,
    pub seconds: u32,
}

/// Fixed for the life of an encoder; only the rate changes while it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub profile: Profile,
    /// The pictures that go in.
    pub input: PixelFormat,
    pub width: u32,
    pub height: u32,
    pub frame_rate: FrameRate,
    /// Bits a second at the start. [`Use::Live`] and [`Use::Broadcast`] keep it. [`Use::Record`] aims
    /// for it over seconds: a hard picture takes more, measured up to three times it, but not more than
    /// `highest_rate`.
    pub rate: u32,
    /// The highest rate this encoder can be set to later, at most [`HIGHEST_RATE`]. For
    /// [`Use::Record`] also what its rate follows a hard picture up to.
    pub highest_rate: u32,
    pub purpose: Use,
}

/// What happens to a picture before it is encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Way {
    /// Nothing: its planes are the stream's.
    AsItIs,
    /// Each two rows of the colour become one.
    HalveColour,
    /// Each column of the colour becomes two.
    DoubleColour,
    /// RGB to Y and CbCr.
    Convert,
}

/// How long a [`Use::Record`] goes from one key picture to the next.
const RECORD_KEY_SECONDS: u64 = 2;

/// More than any card writes; a card's own limit is found when the encoder is made.
pub const LARGEST_SIDE: u32 = 16384;

impl Settings {
    /// Whether they can work together. What only a card knows, such as its largest picture, is
    /// found when the encoder is made.
    pub fn check(&self) -> Result<(), SettingsError> {
        self.way()?;
        let Settings { width, height, .. } = *self;
        if width == 0 || height == 0 {
            return Err(SettingsError::NoSize { width, height });
        }
        if width > LARGEST_SIDE || height > LARGEST_SIDE {
            return Err(SettingsError::TooLarge { width, height });
        }
        let (across, down) = match (self.profile.is_444(), self.input) {
            (false, _) => (2, 2),
            (true, PixelFormat::Yuv422) => (2, 1),
            (true, _) => (1, 1),
        };
        if width % across != 0 || height % down != 0 {
            return Err(SettingsError::OddSize { width, height });
        }
        // measured: the driver takes the colour's rows for longer than they lie in memory there
        if self.profile.is_444() && (1..=32).contains(&(width % 64)) {
            return Err(SettingsError::Sheared444 { width });
        }
        if self.frame_rate.pictures == 0 || self.frame_rate.seconds == 0 {
            return Err(SettingsError::NoFrameRate);
        }
        if self.highest_rate > HIGHEST_RATE {
            let highest = self.highest_rate;
            return Err(SettingsError::AboveCard { highest });
        }
        self.check_rate(self.rate)
    }

    pub(crate) fn way(&self) -> Result<Way, SettingsError> {
        let Settings { input, profile, .. } = *self;
        match (input, profile.is_444()) {
            (PixelFormat::Yuv420, false) | (PixelFormat::Yuv444, true) => Ok(Way::AsItIs),
            (PixelFormat::Yuv422, false) => Ok(Way::HalveColour),
            (PixelFormat::Yuv422, true) => Ok(Way::DoubleColour),
            (PixelFormat::Rgba, _) => Ok(Way::Convert),
            (PixelFormat::Yuv420, true) | (PixelFormat::Yuv444, false) => {
                Err(SettingsError::Refused { input, profile })
            }
        }
    }

    /// After how many pictures a key picture comes by itself; `None` = never.
    pub(crate) fn key_every(&self) -> Option<u32> {
        let FrameRate { pictures, seconds } = self.frame_rate;
        match self.purpose {
            Use::Live | Use::Broadcast => None,
            Use::Record => {
                let every = (u64::from(pictures) * RECORD_KEY_SECONDS).div_ceil(seconds.into());
                Some(u32::try_from(every).unwrap_or(u32::MAX))
            }
        }
    }
}

#[cfg(test)]
#[path = "settings_tests.rs"]
mod tests;
