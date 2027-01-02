//! Our settings in the library's words. Nothing here calls Vulkan.

use pixelforge::{
    ChromaFormat, ColorSpec, ConversionPreference, EncodeConfig, EncodeUsageHint,
    EncoderTuningMode, RateControl, RgbFormat, RgbSource, Source,
};

use crate::settings::Way;
use crate::{Codec, PixelFormat, Profile, Settings, SettingsError, Use};

impl Codec {
    pub(super) fn library(self) -> pixelforge::Codec {
        match self {
            Codec::H264 => pixelforge::Codec::H264,
            Codec::H265 => pixelforge::Codec::H265,
        }
    }
}

impl Settings {
    pub(super) fn chroma(&self) -> ChromaFormat {
        if self.profile.is_444() {
            ChromaFormat::Yuv444
        } else {
            ChromaFormat::Yuv420
        }
    }

    /// For `rate` bits a second. The library never goes above the highest rate of the first one it
    /// is given.
    pub(super) fn rate_control(&self, rate: u32) -> RateControl {
        match self.purpose {
            Use::Live | Use::Broadcast => RateControl::Cbr { bitrate: rate },
            Use::Record => RateControl::Vbr {
                target: rate,
                max: self.highest_rate,
            },
        }
    }

    /// Whether the pictures come with maps where the card takes them. An RGBA picture gets its
    /// brightness only in the library, so there is nothing yet to make one from.
    pub(super) fn wants_maps(&self) -> bool {
        self.purpose == Use::Broadcast
            && self.profile.codec() == Codec::H264
            && self.input != PixelFormat::Rgba
    }

    /// An encoder at the highest rate. `levels` is how many levels of quality the card has.
    pub(super) fn config(&self, levels: u32) -> Result<EncodeConfig, SettingsError> {
        self.check()?;
        let bucket = self.purpose.bucket();
        let codec = self.profile.codec().library();
        let mut config = EncodeConfig::new(codec, self.width, self.height)
            .with_chroma_format(self.chroma())
            .with_rate_control(self.rate_control(self.highest_rate))
            .with_frame_rate(self.frame_rate.pictures, self.frame_rate.seconds)
            .with_gop_size(self.key_every().unwrap_or(u32::MAX))
            .with_virtual_buffer_size_ms(bucket.size_ms)
            .with_initial_virtual_buffer_size_ms(bucket.start_ms);
        config.h264_constrained_baseline = self.profile == Profile::H264ConstrainedBaseline;
        config = match self.purpose {
            // not UltraLowLatency: NVIDIA's 580.196.07 refuses it
            Use::Live => config
                .with_max_reference_frames(1)
                .with_encode_usage_hint(EncodeUsageHint::Streaming)
                .with_encoder_tuning_mode(EncoderTuningMode::LowLatency),
            // Four references, the library's own number: no more than the level of the size allows.
            // The quality level below the highest: that one gave nothing more and took NVIDIA's card
            // 22 ms for a picture in place of 13, see `.claude/rules/card-encode.md`.
            Use::Broadcast => config
                .with_encode_usage_hint(EncodeUsageHint::Streaming)
                .with_encoder_tuning_mode(EncoderTuningMode::HighQuality)
                .with_quality_level(levels.saturating_sub(2)),
            Use::Record => config
                .with_encode_usage_hint(EncodeUsageHint::Recording)
                .with_encoder_tuning_mode(EncoderTuningMode::HighQuality)
                .with_quality_level(levels.saturating_sub(1)),
        };
        if self.way()? == Way::Convert {
            let rgb = RgbSource::new(RgbFormat::RGBx, ColorSpec::Srgb);
            config = config
                .with_source(Source::Rgb(rgb))
                .with_conversion(ConversionPreference::Shader);
        }
        Ok(config)
    }
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
