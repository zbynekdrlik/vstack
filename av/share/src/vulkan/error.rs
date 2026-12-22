use std::fmt;

use ash::vk;

use super::CardIds;
use crate::ShareError;

/// What the card's side of a share can meet.
#[derive(Debug)]
pub enum CardError {
    /// The part without the card.
    Share(ShareError),
    /// A Vulkan call failed.
    Vulkan {
        call: &'static str,
        result: vk::Result,
    },
    /// No Vulkan loader (`libvulkan.so.1`) on this machine.
    NoVulkan(ash::LoadingError),
    /// The program's device was made without this.
    NotEnabled(&'static str),
    /// The card or its driver cannot share such an image.
    Unsupported(&'static str),
    /// The card cannot read a DMA-BUF with this DRM format modifier.
    Modifier(u64),
    /// The writer draws on another card, or with another version of the driver: its memory cannot
    /// be opened here.
    OtherCard { writer: CardIds, reader: CardIds },
    /// The writer's description of its memory is not one this version reads.
    BadHandout(&'static str),
    /// The drawing was begun anew since; only the last one begun can be committed.
    OutdatedDrawing,
    /// The connection's descriptors were taken before.
    AlreadyOpened,
    /// The connection is not the one these pictures came over.
    OtherConnection,
}

impl CardError {
    /// For `map_err`: which call it was.
    pub(crate) fn of(call: &'static str) -> impl Fn(vk::Result) -> Self {
        move |result| CardError::Vulkan { call, result }
    }
}

impl fmt::Display for CardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let CardError::Share(e) = self {
            return e.fmt(f);
        }
        f.write_str("card share: ")?;
        match self {
            CardError::Share(_) => Ok(()),
            CardError::Vulkan { call, result } => write!(f, "{call}: {result:?}"),
            CardError::NoVulkan(e) => write!(f, "no Vulkan: {e}"),
            CardError::NotEnabled(what) => write!(f, "the device was made without {what}"),
            CardError::Unsupported(what) => f.write_str(what),
            CardError::Modifier(m) => {
                write!(f, "the card cannot read the DRM format modifier {m:#018x}")
            }
            CardError::OtherCard { writer, reader } => {
                let what = if writer.device == reader.device {
                    "driver"
                } else {
                    "card"
                };
                write!(
                    f,
                    "the writer uses another {what}: it has {writer}, this program {reader}"
                )
            }
            CardError::BadHandout(why) => write!(f, "the writer's memory: {why}"),
            CardError::OutdatedDrawing => f.write_str("the drawing was begun anew since"),
            CardError::AlreadyOpened => f.write_str("this connection's pictures are open already"),
            CardError::OtherConnection => f.write_str("the pictures of another connection"),
        }
    }
}

impl std::error::Error for CardError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CardError::Share(e) => Some(e),
            CardError::Vulkan { result, .. } => Some(result),
            CardError::NoVulkan(e) => Some(e),
            _ => None,
        }
    }
}

impl From<ShareError> for CardError {
    fn from(e: ShareError) -> Self {
        CardError::Share(e)
    }
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
