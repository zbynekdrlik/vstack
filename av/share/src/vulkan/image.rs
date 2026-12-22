//! One plane's image with its memory, made here or opened from another program's descriptor.

use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};

use ash::vk;

use super::layout::{Memory, Shape};
use super::{CardDevice, CardError};

const HANDLE: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;

/// A plane of a slot, for the program's own commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plane {
    pub image: vk::Image,
    pub format: vk::Format,
    pub extent: vk::Extent2D,
}

impl Plane {
    /// The whole of it: one level, one layer, colour.
    pub const RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
}

/// Destroyed on drop, by [`CardDevice::new`]'s contract when the card is done with it.
#[derive(Debug)]
pub(crate) struct SharedImage {
    card: CardDevice,
    pub plane: Plane,
    memory: vk::DeviceMemory,
}

impl SharedImage {
    /// A new image whose memory other programs can open.
    pub fn export(card: &CardDevice, shape: &Shape) -> Result<(Self, Memory, OwnedFd), CardError> {
        let mut image = Self::image(card, shape)?;
        let needs = image.needs();
        // SAFETY: the card belongs to the instance.
        let types = unsafe {
            let p = card
                .0
                .instance
                .get_physical_device_memory_properties(card.0.physical);
            p.memory_types
        };
        let on_card = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let type_index = (0..32)
            .zip(types)
            .find(|(i, t)| {
                needs.memory_type_bits & (1 << i) != 0 && t.property_flags.contains(on_card)
            })
            .map(|(i, _)| i)
            .ok_or(CardError::Unsupported("no memory on the card for an image"))?;
        let memory = Memory {
            size: needs.size,
            type_index,
        };
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(HANDLE);
        image.allocate(memory, |info| info.push_next(&mut export))?;
        let get = vk::MemoryGetFdInfoKHR::default()
            .memory(image.memory)
            .handle_type(HANDLE);
        // SAFETY: the memory was allocated for this kind of export.
        let fd = unsafe { card.0.memory_fd.get_memory_fd(&get) }
            .map_err(CardError::of("vkGetMemoryFdKHR"))?;
        // SAFETY: a new descriptor that nobody else has.
        Ok((image, memory, unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// The same image over another program's memory. `memory` is what its writer said.
    pub fn import(
        card: &CardDevice,
        shape: &Shape,
        memory: Memory,
        fd: OwnedFd,
    ) -> Result<Self, CardError> {
        let mut image = Self::image(card, shape)?;
        let needs = image.needs();
        if needs.size != memory.size
            || memory.type_index >= 32
            || needs.memory_type_bits & (1 << memory.type_index) == 0
        {
            return Err(CardError::BadHandout("it does not fit the image"));
        }
        image.import_memory(memory, HANDLE, fd)?;
        Ok(image)
    }

    /// An image made elsewhere, still without memory. It is destroyed with this.
    pub(super) fn without_memory(card: &CardDevice, plane: Plane) -> Self {
        Self {
            card: card.clone(),
            plane,
            memory: vk::DeviceMemory::null(),
        }
    }

    /// Put the image over the memory behind `fd`.
    pub(super) fn import_memory(
        &mut self,
        memory: Memory,
        handle: vk::ExternalMemoryHandleTypeFlags,
        fd: OwnedFd,
    ) -> Result<(), CardError> {
        // A successful import owns the descriptor. A failed one leaves it with us, says Vulkan, but
        // NVIDIA's 580.178.04 has closed it after some failures; another thread may have the number.
        let ours = file_of(fd.as_fd());
        let fd = fd.into_raw_fd();
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(handle)
            .fd(fd);
        let done = self.allocate(memory, |info| info.push_next(&mut import));
        if done.is_err() && self.memory == vk::DeviceMemory::null() {
            // SAFETY: only looked at; a closed number is an answer too.
            let now = file_of(unsafe { BorrowedFd::borrow_raw(fd) });
            if ours.is_some() && now == ours {
                // SAFETY: the import failed and the descriptor is still open, so it is ours alone.
                drop(unsafe { OwnedFd::from_raw_fd(fd) });
            }
        }
        done
    }

    /// The image without memory. Both programs come through here: it must be the same for both.
    fn image(card: &CardDevice, shape: &Shape) -> Result<Self, CardError> {
        let usage = vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::STORAGE
            | vk::ImageUsageFlags::COLOR_ATTACHMENT;
        let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(HANDLE);
        let info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(shape.format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .push_next(&mut external);
        let mut sharing = vk::ExternalImageFormatProperties::default();
        let mut limits = vk::ImageFormatProperties2::default().push_next(&mut sharing);
        // SAFETY: the card belongs to the instance, the structures live through the call.
        unsafe {
            card.0
                .instance
                .get_physical_device_image_format_properties2(card.0.physical, &info, &mut limits)
        }
        .map_err(CardError::of("vkGetPhysicalDeviceImageFormatProperties2"))?;
        let max = limits.image_format_properties.max_extent;
        if shape.extent.width > max.width || shape.extent.height > max.height {
            return Err(CardError::Unsupported(
                "the picture is too large for the card",
            ));
        }
        let both =
            vk::ExternalMemoryFeatureFlags::EXPORTABLE | vk::ExternalMemoryFeatureFlags::IMPORTABLE;
        let can = sharing.external_memory_properties.external_memory_features;
        if !can.contains(both) {
            return Err(CardError::Unsupported(
                "the driver cannot share such an image",
            ));
        }

        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(HANDLE);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(shape.format)
            .extent(shape.extent.into())
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external);
        // SAFETY: a supported combination, asked for above.
        let image = unsafe { card.0.device.create_image(&info, None) }
            .map_err(CardError::of("vkCreateImage"))?;
        let plane = Plane {
            image,
            format: shape.format,
            extent: shape.extent,
        };
        Ok(Self::without_memory(card, plane))
    }

    pub(super) fn card(&self) -> &CardDevice {
        &self.card
    }

    pub(super) fn needs(&self) -> vk::MemoryRequirements {
        // SAFETY: a live image of this device.
        unsafe {
            self.card
                .0
                .device
                .get_image_memory_requirements(self.plane.image)
        }
    }

    /// Allocate and bind the memory; `how` says where it comes from. Always memory for this image
    /// alone: some drivers share an image in no other way, and both programs must do the same.
    fn allocate<'a>(
        &mut self,
        memory: Memory,
        how: impl FnOnce(vk::MemoryAllocateInfo<'a>) -> vk::MemoryAllocateInfo<'a>,
    ) -> Result<(), CardError> {
        let mut alone = vk::MemoryDedicatedAllocateInfo::default().image(self.plane.image);
        let mut info = how(vk::MemoryAllocateInfo::default()
            .allocation_size(memory.size)
            .memory_type_index(memory.type_index));
        alone.p_next = info.p_next;
        info.p_next = std::ptr::from_ref(&alone).cast();
        let device = &self.card.0.device;
        // SAFETY: `info` and what it points to live through the call.
        self.memory = unsafe { device.allocate_memory(&info, None) }
            .map_err(CardError::of("vkAllocateMemory"))?;
        // SAFETY: both are new, and the memory was allocated for this image.
        unsafe { device.bind_image_memory(self.plane.image, self.memory, 0) }
            .map_err(CardError::of("vkBindImageMemory"))
    }
}

/// Which file a descriptor is, if it is open.
fn file_of(fd: BorrowedFd<'_>) -> Option<(u64, u64)> {
    let file = rustix::fs::fstat(fd).ok()?;
    Some((file.st_dev, file.st_ino))
}

impl Drop for SharedImage {
    fn drop(&mut self) {
        // SAFETY: ours alone; the card is done with it by CardDevice::new's contract.
        unsafe {
            self.card.0.device.destroy_image(self.plane.image, None);
            self.card.0.device.free_memory(self.memory, None);
        }
    }
}

/// One barrier over all the planes of a slot.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Step {
    pub from: (vk::PipelineStageFlags, vk::AccessFlags),
    pub to: (vk::PipelineStageFlags, vk::AccessFlags),
    pub old_layout: vk::ImageLayout,
    /// From and to which queue family.
    pub families: (u32, u32),
}

/// Record `step`; afterwards the images are in `GENERAL`.
///
/// # Safety
/// `commands` is being recorded, outside a render pass, for a queue of the family `step` names.
pub(crate) unsafe fn record(
    card: &CardDevice,
    commands: vk::CommandBuffer,
    images: &[SharedImage],
    step: Step,
) {
    let barriers: Vec<_> = images
        .iter()
        .map(|i| {
            vk::ImageMemoryBarrier::default()
                .image(i.plane.image)
                .subresource_range(Plane::RANGE)
                .src_access_mask(step.from.1)
                .dst_access_mask(step.to.1)
                .old_layout(step.old_layout)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(step.families.0)
                .dst_queue_family_index(step.families.1)
        })
        .collect();
    // SAFETY: the caller's contract; the images are live.
    unsafe {
        card.0.device.cmd_pipeline_barrier(
            commands,
            step.from.0,
            step.to.0,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &barriers,
        );
    }
}
