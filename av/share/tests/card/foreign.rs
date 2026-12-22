//! The part of a program that is not ours: draws one picture into an image with a DRM format
//! modifier and gives its memory away as a DMA-BUF, as Chromium does through GBM.
#![allow(dead_code)] // the program and the tests use a part each

use std::os::fd::{FromRawFd, OwnedFd};

use card_share::vulkan::ash::{self, vk};
use card_share::vulkan::Plane;

use crate::gpu::Gpu;
use crate::pictures::upload_pattern;

pub const BGRA: vk::Format = vk::Format::B8G8R8A8_UNORM;
pub const RGBA: vk::Format = vk::Format::R8G8B8A8_UNORM;
const HANDLE: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;

/// The modifiers this card has for `format`.
pub fn modifiers(gpu: &Gpu, format: vk::Format) -> Vec<u64> {
    let mut found = vec![vk::DrmFormatModifierPropertiesEXT::default(); 64];
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
        .drm_format_modifier_properties(&mut found);
    let mut all = vk::FormatProperties2::default().push_next(&mut list);
    // SAFETY: the card belongs to the instance, the list holds as many as it says.
    unsafe {
        gpu.instance
            .get_physical_device_format_properties2(gpu.physical, format, &mut all)
    };
    let count = list.drm_format_modifier_count as usize;
    let found = found[..count].iter();
    found.map(|m| m.drm_format_modifier).collect()
}

/// Pattern 1 in a new image: the memory's descriptor, offset and stride. The card is done with it;
/// image and memory live until the process ends.
pub fn draw(
    gpu: &Gpu,
    format: vk::Format,
    extent: vk::Extent2D,
    modifier: u64,
) -> (OwnedFd, u64, u64) {
    let modifiers = [modifier];
    let mut list =
        vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
    let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(HANDLE);
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(format)
        .extent(extent.into())
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::TRANSFER_DST)
        .push_next(&mut external)
        .push_next(&mut list);
    // SAFETY: plain creation on a live device; every handle comes from the call before.
    unsafe {
        let image = gpu.device.create_image(&info, None).expect("an image");
        let needs = gpu.device.get_image_memory_requirements(image);
        let mut alone = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(HANDLE);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(needs.memory_type_bits.trailing_zeros())
            .push_next(&mut alone)
            .push_next(&mut export);
        let memory = gpu.device.allocate_memory(&info, None).expect("memory");
        gpu.device
            .bind_image_memory(image, memory, 0)
            .expect("bind");
        let plane =
            vk::ImageSubresource::default().aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT);
        let lies = gpu.device.get_image_subresource_layout(image, plane);
        upload_pattern(
            gpu,
            &Plane {
                image,
                format,
                extent,
            },
            1,
        );
        let get = vk::MemoryGetFdInfoKHR::default()
            .memory(memory)
            .handle_type(HANDLE);
        let export = ash::khr::external_memory_fd::Device::new(&gpu.instance, &gpu.device);
        let fd = export.get_memory_fd(&get).expect("a descriptor");
        (OwnedFd::from_raw_fd(fd), lies.offset, lies.row_pitch)
    }
}
