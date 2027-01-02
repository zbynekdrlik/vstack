//! Quantization maps: a number for each block of a frame that says how much
//! coarser, or where the device allows it finer, the encoder quantizes it.
//!
//! [`EncodeConfig::with_quantization_map`](crate::EncodeConfig::with_quantization_map)
//! has how to use one.

use ash::vk;
use ash::vk::TaggedStructure;

use super::resources::input_families;
use super::{BitDepth, ChromaFormat, Codec, EncodeConfig, Source};
use crate::error::{PixelForgeError, Result};
use crate::video::{VideoImageParams, create_video_image};
use crate::vulkan::VideoContext;

/// What a device takes as a quantization map of H.264.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuantizationMapSupport {
    /// The map's format: one signed number for each block.
    pub format: vk::Format,
    /// The block of the coded frame that one number is for.
    pub block: vk::Extent2D,
    /// The lowest number, added to the block's QP.
    pub min_qp_delta: i32,
    /// The highest number, added to the block's QP.
    pub max_qp_delta: i32,
    /// How the image lies in memory.
    pub tiling: vk::ImageTiling,
    /// The largest map.
    pub max_extent: vk::Extent2D,
}

impl QuantizationMapSupport {
    /// The size of the map of a frame of this size, `None` when that is more
    /// than the device takes.
    pub fn extent(&self, frame: vk::Extent2D) -> Option<vk::Extent2D> {
        let map = vk::Extent2D {
            width: frame.width.div_ceil(self.block.width),
            height: frame.height.div_ceil(self.block.height),
        };
        let fits = map.width <= self.max_extent.width && map.height <= self.max_extent.height;
        fits.then_some(map)
    }

    /// Of `profile_info`, a profile that encodes H.264: the map with the
    /// smallest blocks. `None` where the device takes no map that can be
    /// copied into.
    pub(crate) fn query(
        context: &VideoContext,
        profile_info: &vk::VideoProfileInfoKHR<'_>,
    ) -> Option<Self> {
        let offered = unsafe {
            context
                .instance()
                .enumerate_device_extension_properties(context.physical_device())
        }
        .unwrap_or_default()
        .iter()
        .any(|e| e.extension_name_as_c_str() == Ok(ash::khr::video_encode_quantization_map::NAME));
        if !offered {
            return None;
        }

        let queue = ash::khr::video_queue::Instance::load(context.entry(), context.instance());
        let mut encode = vk::VideoEncodeCapabilitiesKHR::default();
        let mut h264 = vk::VideoEncodeH264CapabilitiesKHR::default();
        let mut map = vk::VideoEncodeQuantizationMapCapabilitiesKHR::default();
        let mut h264_map = vk::VideoEncodeH264QuantizationMapCapabilitiesKHR::default();
        let mut caps = vk::VideoCapabilitiesKHR::default()
            .push(&mut encode)
            .push(&mut h264)
            .push(&mut map)
            .push(&mut h264_map);
        let result = unsafe {
            (queue.fp().get_physical_device_video_capabilities_khr)(
                context.physical_device(),
                profile_info,
                &mut caps,
            )
        };
        if result != vk::Result::SUCCESS
            || !encode
                .flags
                .contains(vk::VideoEncodeCapabilityFlagsKHR::QUANTIZATION_DELTA_MAP)
        {
            return None;
        }

        let profiles = [*profile_info];
        let mut list = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
        // Every usage that the image will have: Mesa's driver says of each
        // format only what it was asked for.
        let info = vk::PhysicalDeviceVideoFormatInfoKHR::default()
            .image_usage(USAGE)
            .push(&mut list);
        let ask = |count: &mut u32, into: *mut vk::VideoFormatPropertiesKHR<'_>| unsafe {
            (queue.fp().get_physical_device_video_format_properties_khr)(
                context.physical_device(),
                &info,
                count,
                into,
            )
        };
        let mut count = 0;
        if ask(&mut count, std::ptr::null_mut()) != vk::Result::SUCCESS {
            return None;
        }
        let mut blocks =
            vec![vk::VideoFormatQuantizationMapPropertiesKHR::default(); count as usize];
        let mut formats: Vec<_> = blocks
            .iter_mut()
            .map(|block| vk::VideoFormatPropertiesKHR::default().push(block))
            .collect();
        if ask(&mut count, formats.as_mut_ptr()) != vk::Result::SUCCESS {
            return None;
        }
        let kinds: Vec<_> = formats
            .iter()
            .take(count as usize)
            .map(|f| (f.format, f.image_tiling, f.image_usage_flags))
            .collect();
        drop(formats);
        kinds
            .into_iter()
            .zip(blocks)
            .filter(|((_, tiling, usages), _)| {
                let plain = [vk::ImageTiling::OPTIMAL, vk::ImageTiling::LINEAR];
                usages.contains(USAGE) && plain.contains(tiling)
            })
            .map(|((format, tiling, _), block)| Self {
                format,
                block: block.quantization_map_texel_size,
                min_qp_delta: h264_map.min_qp_delta,
                max_qp_delta: h264_map.max_qp_delta,
                tiling,
                max_extent: map.max_quantization_map_extent,
            })
            // the finest, and of those the one the device names first
            .min_by_key(|s| s.block.width * s.block.height)
    }
}

/// What a map is for: the encoder reads it, and a caller copies its numbers
/// into it.
const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::VIDEO_ENCODE_QUANTIZATION_DELTA_MAP_KHR.as_raw()
        | vk::ImageUsageFlags::TRANSFER_DST.as_raw(),
);

/// The map of one frame, from
/// [`InputSlot::quantization_map`](crate::InputSlot::quantization_map).
#[derive(Debug, Clone, Copy)]
pub struct QuantizationMap {
    /// The image, with the usage `TRANSFER_DST`.
    pub image: vk::Image,
    /// Its size: one number for each block of the coded frame.
    pub extent: vk::Extent2D,
    /// What the numbers are.
    pub support: QuantizationMapSupport,
}

/// The map of an encode slot, and its memory.
pub(crate) struct SlotMap {
    pub map: QuantizationMap,
    pub view: vk::ImageView,
    memory: vk::DeviceMemory,
}

impl SlotMap {
    /// For coded frames of this size.
    pub(crate) fn new(
        context: &VideoContext,
        support: QuantizationMapSupport,
        frame: vk::Extent2D,
        profile_info: &vk::VideoProfileInfoKHR<'_>,
    ) -> Result<Self> {
        let extent = support.extent(frame).ok_or_else(|| {
            PixelForgeError::InvalidInput(
                "the quantization map of such a frame is larger than the device takes".to_string(),
            )
        })?;
        let params = VideoImageParams {
            width: extent.width,
            height: extent.height,
            format: support.format,
            usage: USAGE,
            tiling: support.tiling,
            sharing_families: &input_families(context),
            flags: vk::ImageCreateFlags::empty(),
            view_formats: &[],
        };
        let (image, memory, view) = create_video_image(context, &params, profile_info)?;
        Ok(Self {
            map: QuantizationMap {
                image,
                extent,
                support,
            },
            view,
            memory,
        })
    }

    /// # Safety
    /// No queue uses the map any more.
    pub(crate) unsafe fn destroy(&self, device: &ash::Device) {
        unsafe {
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.map.image, None);
            device.free_memory(self.memory, None);
        }
    }
}

impl VideoContext {
    /// What the device takes as the quantization map of an H.264 stream in
    /// the given chroma format, or `None` where it takes none. The third one
    /// is what [`EncodeConfig::h264_constrained_baseline`](crate::EncodeConfig::h264_constrained_baseline)
    /// will be.
    ///
    /// This asks the physical device. Whether the device was made with the
    /// extension and its feature on, only the caller knows.
    pub fn quantization_map_support(
        &self,
        chroma_format: ChromaFormat,
        bit_depth: BitDepth,
        h264_constrained_baseline: bool,
    ) -> Option<QuantizationMapSupport> {
        if !self.supports_encode(Codec::H264) {
            return None;
        }
        self.query_encode_profile(
            Codec::H264,
            chroma_format,
            bit_depth,
            h264_constrained_baseline,
            None,
            |profile, _| QuantizationMapSupport::query(self, profile),
        )
        .ok()
        .flatten()
    }
}

/// Check what of `config` a map cannot go with.
pub(crate) fn check_config(config: &EncodeConfig) -> Result<()> {
    if config.quantization_map && (config.codec != Codec::H264 || config.source != Source::Yuv) {
        return Err(PixelForgeError::InvalidInput(
            "quantization maps are for H.264 from YUV input".to_string(),
        ));
    }
    Ok(())
}

/// The error for a frame that does not come with its map.
pub(crate) fn needs_its_slot() -> PixelForgeError {
    PixelForgeError::InvalidInput(
        "an encoder with quantization maps takes only frames written into its input slots"
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RgbSource;
    use crate::converter::{ColorSpec, RgbFormat};

    #[test]
    fn a_map_has_a_number_for_every_block_of_the_coded_frame() {
        let size = |width, height| vk::Extent2D { width, height };
        let support = QuantizationMapSupport {
            format: vk::Format::R8_SINT,
            block: size(16, 32),
            min_qp_delta: 0,
            max_qp_delta: 51,
            tiling: vk::ImageTiling::LINEAR,
            max_extent: size(121, 35),
        };
        assert_eq!(support.extent(size(1920, 1088)), Some(size(120, 34)));
        assert_eq!(support.extent(size(1921, 1089)), Some(size(121, 35)));
        assert_eq!(support.extent(size(1937, 1089)), None);
        assert_eq!(support.extent(size(1921, 1121)), None);
    }

    #[test]
    fn maps_are_for_h264_from_yuv() {
        let rgb = Source::Rgb(RgbSource::new(RgbFormat::RGBx, ColorSpec::Srgb));
        let check =
            |config: EncodeConfig| check_config(&config.with_quantization_map(true)).is_ok();
        assert!(check(EncodeConfig::h264(64, 64)));
        assert!(!check(EncodeConfig::h264(64, 64).with_source(rgb)));
        assert!(!check(EncodeConfig::h265(64, 64)));
        assert!(!check(EncodeConfig::av1(64, 64)));
        assert!(check_config(&EncodeConfig::h265(64, 64)).is_ok());
    }
}
