//! What is made on a card: memory, images, commands, time stamps.

use std::ptr::NonNull;
use std::sync::Arc;

use ash::vk;

use crate::job::Stamps;
use crate::memory::{memory_type, Mapped, Place};
use crate::{Card, Error};

/// Makes things on a card and destroys them, all together, when it is dropped. Whoever hands the
/// card work with them waits for the end of it first, see [`InUse`](crate::InUse).
pub struct Kit {
    card: Arc<Card>,
    objects: Vec<Object>,
}

/// What has to be destroyed before the device.
pub(crate) enum Object {
    Buffer(vk::Buffer),
    Image(vk::Image),
    ImageView(vk::ImageView),
    Memory(vk::DeviceMemory),
    CommandPool(vk::CommandPool),
    QueryPool(vk::QueryPool),
    DescriptorPool(vk::DescriptorPool),
    DescriptorSetLayout(vk::DescriptorSetLayout),
    PipelineLayout(vk::PipelineLayout),
    Pipeline(vk::Pipeline),
}

/// An image on the card that shaders write and read. Its layout there is `GENERAL`, see
/// [`Job::renew`](crate::Job::renew).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Image {
    pub image: vk::Image,
    /// The whole of it.
    pub view: vk::ImageView,
    pub format: vk::Format,
    pub extent: vk::Extent2D,
}

impl Image {
    /// The whole of it: one level, one layer, colour.
    pub const RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    };
}

/// What a buffer of a kit can be for: shaders and copies. More would need more than this crate asks
/// Vulkan for, such as other memory or a list of video profiles.
const OF_BUFFERS: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::STORAGE_BUFFER.as_raw()
        | vk::BufferUsageFlags::TRANSFER_SRC.as_raw()
        | vk::BufferUsageFlags::TRANSFER_DST.as_raw(),
);
/// The same for an image.
const OF_IMAGES: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::STORAGE.as_raw()
        | vk::ImageUsageFlags::TRANSFER_SRC.as_raw()
        | vk::ImageUsageFlags::TRANSFER_DST.as_raw(),
);

impl Kit {
    pub fn new(card: &Arc<Card>) -> Self {
        Self {
            card: Arc::clone(card),
            objects: Vec::new(),
        }
    }

    pub fn card(&self) -> &Arc<Card> {
        &self.card
    }

    /// Takes over everything made so far and leaves an empty kit behind.
    pub fn take(&mut self) -> Self {
        let empty = Self::new(&self.card);
        std::mem::replace(self, empty)
    }

    /// How many things it will destroy.
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Hands over something made on this card, to be destroyed with the kit.
    pub(crate) fn keep(&mut self, object: Object) {
        self.objects.push(object);
    }

    /// Memory of the card itself, for shaders (`STORAGE_BUFFER`) or copies (`TRANSFER_SRC`,
    /// `TRANSFER_DST`), as is all of a kit.
    pub fn card_buffer(
        &mut self,
        bytes: usize,
        usage: vk::BufferUsageFlags,
    ) -> Result<vk::Buffer, Error> {
        let (buffer, _) = self.buffer(bytes, usage, Place::Card)?;
        Ok(buffer)
    }

    /// Memory that the processor and the card both see. What is in it at first is anybody's guess.
    pub fn system_buffer(
        &mut self,
        bytes: usize,
        usage: vk::BufferUsageFlags,
    ) -> Result<(vk::Buffer, Mapped), Error> {
        let (buffer, memory) = self.buffer(bytes, usage, Place::System)?;
        let flags = vk::MemoryMapFlags::empty();
        // SAFETY: the memory is visible to the processor and not mapped yet. It stays mapped until
        // it is freed with the kit.
        let start = unsafe { (self.card.device()).map_memory(memory, 0, vk::WHOLE_SIZE, flags)? };
        let start = NonNull::new(start.cast()).ok_or(vk::Result::ERROR_MEMORY_MAP_FAILED)?;
        // SAFETY: as above; the memory is at least `bytes` long, and any bytes are valid ones.
        Ok((buffer, unsafe { Mapped::new(start, bytes) }))
    }

    fn buffer(
        &mut self,
        bytes: usize,
        usage: vk::BufferUsageFlags,
        place: Place,
    ) -> Result<(vk::Buffer, vk::DeviceMemory), Error> {
        // Vulkan forbids both, but no driver says so.
        if bytes == 0 || usage.is_empty() {
            return Err(Error::Wrong("a buffer of nothing or for nothing"));
        }
        if !OF_BUFFERS.contains(usage) {
            return Err(Error::Wrong("a buffer that is not for shaders or copies"));
        }
        if bytes as u64 > self.card.longest_buffer {
            return Err(Error::Unsupported("a buffer of this size"));
        }
        let info = vk::BufferCreateInfo::default()
            .size(bytes as u64)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: `info` lives through the call.
        let buffer = unsafe { self.card.device().create_buffer(&info, None)? };
        self.keep(Object::Buffer(buffer));
        // SAFETY: the buffer was made on this device.
        let needs = unsafe { self.card.device().get_buffer_memory_requirements(buffer) };
        let memory = self.memory(&needs, place)?;
        // SAFETY: the memory was made for this buffer, which has none yet.
        unsafe { self.card.device().bind_buffer_memory(buffer, memory, 0)? };
        Ok((buffer, memory))
    }

    fn memory(
        &mut self,
        needs: &vk::MemoryRequirements,
        place: Place,
    ) -> Result<vk::DeviceMemory, Error> {
        if needs.size > self.card.most_memory {
            return Err(Error::Unsupported("so much memory at once"));
        }
        let kind = memory_type(&self.card.memory, needs, place).ok_or(Error::NoMemoryType)?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind);
        // SAFETY: `info` lives through the call.
        let memory = unsafe { self.card.device().allocate_memory(&info, None)? };
        self.keep(Object::Memory(memory));
        Ok(memory)
    }

    /// An image in the memory of the card, for shaders (`STORAGE`) and for the copies that
    /// `besides` says (`TRANSFER_SRC`, `TRANSFER_DST`). Its format is an ordinary one: colours, not
    /// compressed. `families` are the queue families that use it beside that of the lanes, such as
    /// the one `card_encode` copies with; then nobody has to hand it over from one to the other.
    pub fn image(
        &mut self,
        format: vk::Format,
        extent: vk::Extent2D,
        besides: vk::ImageUsageFlags,
        families: &[u32],
    ) -> Result<Image, Error> {
        if !OF_IMAGES.contains(besides) {
            return Err(Error::Wrong("an image that is not for shaders or copies"));
        }
        if !ordinary(format) {
            return Err(Error::Wrong("an image of depths or of several planes"));
        }
        if families.iter().any(|family| *family >= self.card.families) {
            return Err(Error::Wrong(
                "an image for a queue family that is not there",
            ));
        }
        let usage = vk::ImageUsageFlags::STORAGE | besides;
        self.check_image(format, extent, usage)?;
        let mut families: Vec<u32> = families
            .iter()
            .copied()
            .chain([self.card.family()])
            .collect();
        families.sort_unstable();
        families.dedup();
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(extent.into())
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(sharing(&families))
            .queue_family_indices(&families);
        // SAFETY: `info` lives through the call, and the card has such images.
        let image = unsafe { self.card.device().create_image(&info, None)? };
        self.keep(Object::Image(image));
        // SAFETY: the image was made on this device.
        let needs = unsafe { self.card.device().get_image_memory_requirements(image) };
        let memory = self.memory(&needs, Place::Card)?;
        // SAFETY: the memory was made for this image, which has none yet.
        unsafe { self.card.device().bind_image_memory(image, memory, 0)? };

        let info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .subresource_range(Image::RANGE);
        // SAFETY: `info` lives through the call, and the image has its memory.
        let view = unsafe { self.card.device().create_image_view(&info, None)? };
        self.keep(Object::ImageView(view));
        Ok(Image {
            image,
            view,
            format,
            extent,
        })
    }

    /// Whether the card has such an image. It is not allowed to try.
    fn check_image(
        &self,
        format: vk::Format,
        extent: vk::Extent2D,
        usage: vk::ImageUsageFlags,
    ) -> Result<(), Error> {
        if extent.width == 0 || extent.height == 0 {
            return Err(Error::Wrong("an image without a pixel"));
        }
        let (kind, tiling) = (vk::ImageType::TYPE_2D, vk::ImageTiling::OPTIMAL);
        let flags = vk::ImageCreateFlags::empty();
        // SAFETY: the card belongs to the instance.
        let most = unsafe {
            (self.card.instance()).get_physical_device_image_format_properties(
                self.card.physical(),
                format,
                kind,
                tiling,
                usage,
                flags,
            )
        };
        let most = match most {
            Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED) => {
                return Err(Error::Unsupported("images of this format for these uses"));
            }
            most => most?.max_extent,
        };
        if extent.width > most.width || extent.height > most.height {
            return Err(Error::Unsupported("images of this size"));
        }
        Ok(())
    }

    /// Commands for `count` pieces of work at once, on any of the lanes. They belong to one thread
    /// at a time.
    pub fn command_buffers(&mut self, count: usize) -> Result<Vec<vk::CommandBuffer>, Error> {
        let count = some(count)?;
        let info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(self.card.family());
        // SAFETY: `info` lives through the call.
        let pool = unsafe { self.card.device().create_command_pool(&info, None)? };
        self.keep(Object::CommandPool(pool));
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(count);
        // SAFETY: as above; nobody else has the pool.
        Ok(unsafe { self.card.device().allocate_command_buffers(&info)? })
    }

    /// Room for `each` time stamps, at least two and at most [`Stamps::MOST`], in every one of so
    /// many places. `None` in every place when the card has no time stamps.
    pub fn stamps(&mut self, places: usize, each: usize) -> Result<Vec<Option<Stamps>>, Error> {
        let count = some(places.saturating_mul(each))?;
        if !(2..=Stamps::MOST).contains(&each) {
            return Err(Error::Wrong("so many time stamps in one place"));
        }
        if self.card.clock.is_none() {
            return Ok(vec![None; places]);
        }
        let info = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::TIMESTAMP)
            .query_count(count);
        // SAFETY: `info` lives through the call.
        let pool = unsafe { self.card.device().create_query_pool(&info, None)? };
        self.keep(Object::QueryPool(pool));
        let of = |place| Some(Stamps::of(pool, place, each));
        Ok((0..places).map(of).collect())
    }
}

/// How many of something, which Vulkan counts with 32 bits and never lets be none.
fn some(count: usize) -> Result<u32, Error> {
    let count = u32::try_from(count).ok().filter(|count| *count > 0);
    count.ok_or(Error::Wrong("none or too many of them"))
}

/// Whether an image of this format has pixels of one plane that shaders could write. It leaves out
/// depths, compressed blocks and what the extensions brought, such as several planes in one image.
fn ordinary(format: vk::Format) -> bool {
    let (first, last) = (
        vk::Format::R4G4_UNORM_PACK8,
        vk::Format::E5B9G9R9_UFLOAT_PACK32,
    );
    (first..=last).contains(&format)
}

/// How different queue families use an image. With only one, Vulkan does not look at the list.
fn sharing(families: &[u32]) -> vk::SharingMode {
    match families {
        [_] => vk::SharingMode::EXCLUSIVE,
        _ => vk::SharingMode::CONCURRENT,
    }
}

impl Drop for Kit {
    fn drop(&mut self) {
        // The opposite order of their making.
        while let Some(object) = self.objects.pop() {
            // SAFETY: the objects were made on this device, nobody else destroys them, and whoever
            // handed the card work with them answers for its end (`Card::submit`).
            unsafe { object.destroy(self.card.device()) };
        }
    }
}

impl Object {
    /// # Safety
    ///
    /// The object was made on this device, the card does not use it, and nobody will again.
    unsafe fn destroy(self, device: &ash::Device) {
        // SAFETY: the caller answers for it.
        unsafe {
            match self {
                Self::Buffer(it) => device.destroy_buffer(it, None),
                Self::Image(it) => device.destroy_image(it, None),
                Self::ImageView(it) => device.destroy_image_view(it, None),
                Self::Memory(it) => device.free_memory(it, None),
                Self::CommandPool(it) => device.destroy_command_pool(it, None),
                Self::QueryPool(it) => device.destroy_query_pool(it, None),
                Self::DescriptorPool(it) => device.destroy_descriptor_pool(it, None),
                Self::DescriptorSetLayout(it) => device.destroy_descriptor_set_layout(it, None),
                Self::PipelineLayout(it) => device.destroy_pipeline_layout(it, None),
                Self::Pipeline(it) => device.destroy_pipeline(it, None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_belongs_to_one_family_or_to_all_that_use_it() {
        assert_eq!(sharing(&[2]), vk::SharingMode::EXCLUSIVE);
        assert_eq!(sharing(&[0, 2]), vk::SharingMode::CONCURRENT);
    }

    #[test]
    fn an_ordinary_format_has_colours_in_one_plane() {
        for yes in [
            vk::Format::R4G4_UNORM_PACK8,
            vk::Format::R8_UNORM,
            vk::Format::R8G8_UNORM,
            vk::Format::E5B9G9R9_UFLOAT_PACK32,
        ] {
            assert!(ordinary(yes), "{yes:?}");
        }
        for no in [
            vk::Format::UNDEFINED,
            vk::Format::D16_UNORM,
            vk::Format::BC1_RGB_UNORM_BLOCK,
            vk::Format::G8_B8R8_2PLANE_420_UNORM,
        ] {
            assert!(!ordinary(no), "{no:?}");
        }
    }

    #[test]
    fn none_and_too_many_are_no_count() {
        assert_eq!(some(1).unwrap(), 1);
        assert_eq!(some(u32::MAX as usize).unwrap(), u32::MAX);
        for count in [0, 1 << 32, usize::MAX] {
            assert!(matches!(some(count), Err(Error::Wrong(_))));
        }
    }
}
