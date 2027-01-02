//! An image of this module's own, on the card.

use card_share::vulkan::ash::{self, vk};

use super::{EncodeDevice, EncodeError};

/// The kind of memory on the card itself that has what something `needs`.
///
/// # Safety
/// `physical` is a card of `instance`, which is live.
pub(super) unsafe fn on_card(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    needs: &vk::MemoryRequirements,
) -> Result<u32, EncodeError> {
    // SAFETY: the caller's contract.
    let types = unsafe { instance.get_physical_device_memory_properties(physical) }.memory_types;
    let there = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    (0..32)
        .find(|&i| {
            needs.memory_type_bits & (1 << i) != 0
                && types[i as usize].property_flags.contains(there)
        })
        .ok_or_else(|| EncodeError::Unsupported("no memory on the card".into()))
}

/// Destroyed on drop, so only when the card is done with it.
pub(super) struct OwnImage {
    device: EncodeDevice,
    pub image: vk::Image,
    memory: vk::DeviceMemory,
}

impl OwnImage {
    pub fn new(
        device: &EncodeDevice,
        format: vk::Format,
        extent: vk::Extent2D,
        usage: vk::ImageUsageFlags,
    ) -> Result<Self, EncodeError> {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(extent.into())
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage);
        let on = &device.0;
        // SAFETY: a live device; formats every card has for these uses.
        let image = unsafe { on.device.create_image(&info, None) }
            .map_err(EncodeError::of("vkCreateImage"))?;
        let mut own = Self {
            device: device.clone(),
            image,
            memory: vk::DeviceMemory::null(),
        };
        // SAFETY: a live image, and the card belongs to the instance.
        let (needs, index) = unsafe {
            let needs = on.device.get_image_memory_requirements(image);
            (needs, on_card(&on.instance, on.physical, &needs)?)
        };
        let mut alone = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(index)
            .push_next(&mut alone);
        // SAFETY: what the image needs; bound once, right after.
        unsafe {
            own.memory = on
                .device
                .allocate_memory(&info, None)
                .map_err(EncodeError::of("vkAllocateMemory"))?;
            on.device
                .bind_image_memory(image, own.memory, 0)
                .map_err(EncodeError::of("vkBindImageMemory"))?;
        }
        Ok(own)
    }
}

impl Drop for OwnImage {
    fn drop(&mut self) {
        // SAFETY: ours alone, and the card is done with it.
        unsafe {
            self.device.0.device.destroy_image(self.image, None);
            self.device.0.device.free_memory(self.memory, None);
        }
    }
}
