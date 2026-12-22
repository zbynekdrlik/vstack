use std::fmt;

use card_share::vulkan::ash::vk;
use card_share::{PixelFormat, ShareSpec};
use pixelforge::PixelForgeError;

use super::MAX_WAITING;
use crate::{Settings, SettingsError};

/// What the encoder on the card can meet.
#[derive(Debug)]
pub enum EncodeError {
    /// The settings, or a change of the rate.
    Settings(SettingsError),
    /// A Vulkan call failed.
    Vulkan {
        call: &'static str,
        result: vk::Result,
    },
    /// The device is gone: a reset of the driver, or of the card. Everything on it has to be made
    /// again.
    DeviceLost,
    /// No Vulkan loader (`libvulkan.so.1`) on this machine.
    NoVulkan(Box<dyn std::error::Error + Send + Sync>),
    /// The program's device was made without this.
    NotEnabled(&'static str),
    /// The card or its driver cannot do what was asked.
    Unsupported(String),
    /// The picture is not of the size and format of the settings.
    OtherPicture {
        format: PixelFormat,
        width: u32,
        height: u32,
        settings: Settings,
    },
    /// The planes handed over are not those of a picture with these settings.
    BadPlanes(&'static str),
    /// [`MAX_WAITING`] packets wait and nobody takes them. The picture was not encoded.
    PacketsWait,
    /// The [`super::Packets`] of this encoder were dropped.
    NobodyTakes,
    /// The encoder is gone, and every packet it wrote was given.
    Ended,
    /// The library could not write a picture. The pictures after it may need it, so ask for a key
    /// picture, or make a new encoder.
    Library(String),
}

impl EncodeError {
    /// For `map_err`: which call it was.
    pub(crate) fn of(call: &'static str) -> impl Fn(vk::Result) -> Self {
        move |result| match result {
            vk::Result::ERROR_DEVICE_LOST => EncodeError::DeviceLost,
            result => EncodeError::Vulkan { call, result },
        }
    }

    /// For `map_err`: an error of pixelforge, which is no part of this interface.
    pub(super) fn library(e: PixelForgeError) -> Self {
        match e {
            PixelForgeError::DeviceLost => EncodeError::DeviceLost,
            PixelForgeError::Vulkan { call, result } => {
                EncodeError::of(call)(vk::Result::from_raw(result.as_raw()))
            }
            // the settings were checked before, so it is this card that has not so much
            PixelForgeError::NoSuitableDevice(why) | PixelForgeError::InvalidInput(why) => {
                EncodeError::Unsupported(why)
            }
            other => EncodeError::Library(other.to_string()),
        }
    }

    pub(crate) fn other_picture(spec: &ShareSpec, settings: &Settings) -> Self {
        EncodeError::OtherPicture {
            format: spec.format,
            width: spec.width,
            height: spec.height,
            settings: *settings,
        }
    }
}

impl From<SettingsError> for EncodeError {
    fn from(e: SettingsError) -> Self {
        EncodeError::Settings(e)
    }
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let EncodeError::Settings(e) = self {
            return e.fmt(f);
        }
        f.write_str("card encode: ")?;
        match self {
            EncodeError::Settings(_) => Ok(()),
            EncodeError::Vulkan { call, result } => write!(f, "{call}: {result:?}"),
            EncodeError::DeviceLost => f.write_str("the Vulkan device is lost"),
            EncodeError::NoVulkan(e) => write!(f, "no Vulkan: {e}"),
            EncodeError::NotEnabled(what) => write!(f, "the device was made without {what}"),
            EncodeError::Unsupported(why) => write!(f, "the card cannot do it: {why}"),
            EncodeError::OtherPicture {
                format,
                width,
                height,
                settings: s,
            } => write!(
                f,
                "a picture of {width}x{height} in {format:?}, this encoder takes {}x{} in {:?}",
                s.width, s.height, s.input
            ),
            EncodeError::BadPlanes(why) => write!(f, "the picture's planes: {why}"),
            EncodeError::PacketsWait => write!(f, "{MAX_WAITING} packets wait, nobody takes them"),
            EncodeError::NobodyTakes => f.write_str("the packets' receiver is gone"),
            EncodeError::Ended => f.write_str("the encoder has ended"),
            EncodeError::Library(why) => write!(f, "the library: {why}"),
        }
    }
}

impl std::error::Error for EncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EncodeError::Settings(e) => Some(e),
            EncodeError::Vulkan { result, .. } => Some(result),
            EncodeError::NoVulkan(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
