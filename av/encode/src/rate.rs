//! The rules of the bit rate.

use crate::{Settings, SettingsError, Use};

/// Bits a second a card writes at most, H.264 and H.265 alike (RTX 2070 SUPER, driver 580.196.07).
pub const HIGHEST_RATE: u32 = 120_000_000;

/// The bucket the rate control keeps, in milliseconds of the bit rate: how far one picture may go
/// above its share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bucket {
    pub size_ms: u32,
    /// How full it is at the start. Below the size: Vulkan does not allow them equal.
    pub start_ms: u32,
}

impl Use {
    pub(crate) fn bucket(self) -> Bucket {
        match self {
            // a key picture may take some pictures' time on the line, not a second
            Use::Live => Bucket {
                size_ms: 200,
                start_ms: 100,
            },
            Use::Broadcast | Use::Record => Bucket {
                size_ms: 1000,
                start_ms: 500,
            },
        }
    }
}

impl Settings {
    /// Whether an encoder with these settings can go to `rate` while it runs.
    pub(crate) fn check_rate(&self, rate: u32) -> Result<(), SettingsError> {
        let highest = self.highest_rate;
        if rate == 0 {
            return Err(SettingsError::NoRate);
        }
        if rate > highest {
            return Err(SettingsError::AboveHighest { rate, highest });
        }
        Ok(())
    }
}
