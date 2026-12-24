//! What a receiver asks the SDK for (vstack#51): its pixel format and which of the source's
//! streams it takes. The SDK's values are `Processing.NDI.Recv.h`'s (DistroAV's public copy).

use super::{
    NdiLibrary, NDILIB_RECV_BANDWIDTH_HIGHEST, NDILIB_RECV_BANDWIDTH_LOWEST,
    NDILIB_RECV_COLOR_FORMAT_BGRX_BGRA, NDILIB_RECV_COLOR_FORMAT_FASTEST,
    NDILIB_RECV_COLOR_FORMAT_UYVY_BGRA,
};
use std::ffi::c_int;

/// The pixel format a receiver asks the SDK for (vstack#51).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecvColor {
    /// BGRX, or BGRA for a frame with alpha: 4 bytes a pixel (what camera-box and obs take).
    #[default]
    BgrxBgra,
    /// UYVY (4:2:2, 2 bytes a pixel, NDI's codec's own output: no conversion in the SDK), or
    /// BGRA for a frame with alpha.
    UyvyBgra,
    /// The library's own form, which it converts nothing for (the SDK's `fastest`): UYVY, with alpha
    /// behind it for a frame with alpha, which is not lent ([`super::HeldVideo`]). An interlaced source
    /// comes as single fields and another format may come: [`super::NdiReceiver::refused`].
    UyvyUyva,
}

impl RecvColor {
    /// The SDK's `NDIlib_recv_color_format_e` value.
    pub(super) fn sdk(self) -> c_int {
        match self {
            Self::BgrxBgra => NDILIB_RECV_COLOR_FORMAT_BGRX_BGRA,
            Self::UyvyBgra => NDILIB_RECV_COLOR_FORMAT_UYVY_BGRA,
            Self::UyvyUyva => NDILIB_RECV_COLOR_FORMAT_FASTEST,
        }
    }

    /// The SDK's name for it; for its `fastest` what that gives.
    pub fn name(self) -> &'static str {
        match self {
            Self::BgrxBgra => "BGRX_BGRA",
            Self::UyvyBgra => "UYVY_BGRA",
            Self::UyvyUyva => "UYVY_UYVA",
        }
    }
}

/// Which of a source's streams a receiver takes (vstack#51).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RecvBandwidth {
    /// The full picture.
    #[default]
    Highest,
    /// The source's low-bandwidth proxy (preview) stream: a smaller picture, a lighter decode.
    Lowest,
}

impl RecvBandwidth {
    /// The SDK's `NDIlib_recv_bandwidth_e` value.
    pub(super) fn sdk(self) -> c_int {
        match self {
            Self::Highest => NDILIB_RECV_BANDWIDTH_HIGHEST,
            Self::Lowest => NDILIB_RECV_BANDWIDTH_LOWEST,
        }
    }
}

/// How a receiver is created: [`NdiReceiver::connect_with_options`]. The default is what
/// [`NdiReceiver::connect_with`] has always asked for (BGRX/BGRA, the full stream).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecvOptions {
    pub color: RecvColor,
    pub bandwidth: RecvBandwidth,
    /// Which library receives.
    pub library: NdiLibrary,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SDK's values (Processing.NDI.Recv.h): BGRX_BGRA 0, UYVY_BGRA 1; highest 100,
    /// lowest 0. The old constant names were swapped, the values were not.
    #[test]
    fn each_choice_is_the_sdks_value() {
        assert_eq!(RecvColor::BgrxBgra.sdk(), 0);
        assert_eq!(RecvColor::UyvyBgra.sdk(), 1);
        assert_eq!(RecvBandwidth::Highest.sdk(), 100);
        assert_eq!(RecvBandwidth::Lowest.sdk(), 0);
        assert_eq!(
            RecvOptions::default(),
            RecvOptions {
                color: RecvColor::BgrxBgra,
                bandwidth: RecvBandwidth::Highest,
                library: NdiLibrary::Sdk,
            }
        );
        assert_eq!(RecvColor::BgrxBgra.name(), "BGRX_BGRA");
        assert_eq!(RecvColor::UyvyBgra.name(), "UYVY_BGRA");
    }
}
