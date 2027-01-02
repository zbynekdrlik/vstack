//! The map that goes with a broadcast's picture in H.264: which squares of it may be coarser than the
//! others. `map.wgsl` says which, and works it out from the picture's brightness on the card.
//!
//! An encoder with one quantiser for the whole picture, as Vulkan's rate control has it, spends its
//! bits where much happens. In a dark flat place the faint grain falls under that quantiser: the
//! squares stand still, and jump with the next picture that puts them right (vstack#249).

use card_share::vulkan::ash::vk;
use card_share::vulkan::ash::{self, khr};
use pfash::vk as pfvk;
use pixelforge::{QuantizationMap, QuantizationMapSupport};

use super::image::on_card;
use super::EncodeError;

/// `map.wgsl`, compiled by `build.rs`.
const SHADER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/map.spv"));
/// The side of a square of the map, in samples.
const SQUARE: u32 = 16;
/// So many words of the map are in a group of the shader, across and down.
const GROUP: u32 = 8;
/// So much higher is the QP of a square that is not dark and flat. 2 gave the dark places little more
/// than half as much, and 6 took twice as much from the whole picture for a little more.
const COARSER: i32 = 4;

/// The layout in which the encoder reads a map, which this version of `ash` does not know.
pub(super) const READ_BY_ENCODER: vk::ImageLayout =
    vk::ImageLayout::from_raw(pfvk::ImageLayout::VIDEO_ENCODE_QUANTIZATION_MAP_KHR.as_raw());

/// So many numbers of this format are in four bytes: NVIDIA's cards take one byte for each, AMD's two
/// or four. `None` when the shader does not write it.
fn in_word(format: pfvk::Format) -> Option<u32> {
    match format {
        pfvk::Format::R8_SINT => Some(4),
        pfvk::Format::R16_SINT => Some(2),
        pfvk::Format::R32_SINT => Some(1),
        _ => None,
    }
}

/// Whether the card takes the maps that the shader makes, of a picture of this size.
pub(super) fn fits(card: &QuantizationMapSupport, width: u32, height: u32) -> bool {
    let square = pfvk::Extent2D {
        width: SQUARE,
        height: SQUARE,
    };
    // AMD's cards take larger numbers. The shader can write them, but no card of theirs has shown yet what
    // becomes of the picture (vstack#249).
    card.format == pfvk::Format::R8_SINT
        && card.block == square
        && (card.min_qp_delta..=card.max_qp_delta).contains(&0)
        && card.max_qp_delta >= COARSER
        && card.extent(pfvk::Extent2D { width, height }).is_some()
}

/// What the maps of a stream look like.
#[derive(Clone, Copy)]
pub(super) struct Form {
    /// One number for each square of the picture as the encoder has it, which can be larger.
    pub size: vk::Extent2D,
    /// So many numbers are in four bytes: 4, 2 or 1.
    pub in_word: u32,
}

impl Form {
    /// That of the library's maps, when the card [`fits`].
    pub fn of(map: &QuantizationMap) -> Option<Self> {
        let size = vk::Extent2D {
            width: map.extent.width,
            height: map.extent.height,
        };
        let in_word = in_word(map.support.format)?;
        Some(Self { size, in_word })
    }
}

/// Makes the maps of one stream.
pub(super) struct Mapper {
    /// The picture's brightness, as the shader reads it: the planes of a program can only be copied.
    samples: OwnBuffer,
    map: OwnBuffer,
    settings: Settings,
    form: Form,
    bindings: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    push: khr::push_descriptor::Device,
    device: ash::Device,
}

/// `Settings` of the shader.
#[derive(Clone, Copy)]
struct Settings {
    picture: [u32; 2],
    row: u32,
    map_row: u32,
    in_word: u32,
}

impl Settings {
    /// The shader's structure, whose length is a multiple of its alignment, 8.
    const LENGTH: usize = 24;

    fn bytes(self) -> [u8; Self::LENGTH] {
        let [width, height] = self.picture;
        let all = [width, height, self.row, self.map_row, self.in_word, 0].map(u32::to_ne_bytes);
        std::array::from_fn(|n| all[n / 4][n % 4])
    }
}

impl Mapper {
    /// For pictures of the size `picture`, and maps of this form.
    ///
    /// # Safety
    /// A live device of `physical` and `instance`, with `VK_KHR_push_descriptor`. Both outlive this
    /// value, and the card is done with its work when it is dropped.
    pub unsafe fn new(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
        picture: vk::Extent2D,
        form: Form,
    ) -> Result<Self, EncodeError> {
        let settings = Settings {
            picture: [picture.width, picture.height],
            row: picture.width.div_ceil(4),
            map_row: form.size.width.div_ceil(form.in_word),
            in_word: form.in_word,
        };
        let buffer = |words: u32, rows: u32, copies| {
            let usage = vk::BufferUsageFlags::STORAGE_BUFFER | copies;
            let bytes = u64::from(words) * 4 * u64::from(rows);
            // SAFETY: the caller's contract.
            unsafe { OwnBuffer::new(instance, physical, device, bytes, usage) }
        };
        let to = vk::BufferUsageFlags::TRANSFER_DST;
        let from = vk::BufferUsageFlags::TRANSFER_SRC;
        let mut mapper = Self {
            samples: buffer(settings.row, picture.height, to)?,
            map: buffer(settings.map_row, form.size.height, from)?,
            settings,
            form,
            bindings: vk::DescriptorSetLayout::null(),
            layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            push: khr::push_descriptor::Device::new(instance, device),
            device: device.clone(),
        };
        // SAFETY: the caller's contract. The drop of `mapper` cleans up after an error.
        unsafe { mapper.make_pipeline()? };
        Ok(mapper)
    }

    unsafe fn make_pipeline(&mut self) -> Result<(), EncodeError> {
        let bindings = [0, 1].map(|n| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(n)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        });
        let info = vk::DescriptorSetLayoutCreateInfo::default()
            .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
            .bindings(&bindings);
        // SAFETY: `new`'s contract, here and below: a live device. `info` lives through each call.
        self.bindings = unsafe { self.device.create_descriptor_set_layout(&info, None) }
            .map_err(EncodeError::of("vkCreateDescriptorSetLayout"))?;
        let sets = [self.bindings];
        let settings = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(Settings::LENGTH as u32)];
        let info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&sets)
            .push_constant_ranges(&settings);
        // SAFETY: as above.
        self.layout = unsafe { self.device.create_pipeline_layout(&info, None) }
            .map_err(EncodeError::of("vkCreatePipelineLayout"))?;
        let words: Vec<u32> = SHADER
            .as_chunks()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        let info = vk::ShaderModuleCreateInfo::default().code(&words);
        // SAFETY: naga made the shader and found it valid.
        let shader = unsafe { self.device.create_shader_module(&info, None) }
            .map_err(EncodeError::of("vkCreateShaderModule"))?;
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(shader)
            .name(c"main");
        let info = [vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(self.layout)];
        // SAFETY: the layout has the shader's two bindings and its settings. The pipeline needs the
        // shader only while it is made.
        let made = unsafe {
            let cache = vk::PipelineCache::null();
            let made = self.device.create_compute_pipelines(cache, &info, None);
            self.device.destroy_shader_module(shader, None);
            made
        };
        let made = made.map_err(|(_, e)| EncodeError::of("vkCreateComputePipelines")(e))?;
        self.pipeline = made[0];
        Ok(())
    }

    /// Records the making of the map of the picture `brightness`, into `map`.
    ///
    /// # Safety
    /// - `commands` are recorded, outside a render pass, for a queue that computes, and run after
    ///   those of the last call on the same queue.
    /// - `brightness` is a picture of this size in one byte for each sample, in `GENERAL`, and what
    ///   was written there is made visible for a copy.
    /// - `map` is an image of the form that `new` was told, and nobody needs what it holds or uses it
    ///   until the commands are done. They leave it in the layout `after`.
    pub unsafe fn record(
        &self,
        commands: vk::CommandBuffer,
        brightness: vk::Image,
        map: vk::Image,
        after: vk::ImageLayout,
    ) {
        use vk::{AccessFlags as Access, PipelineStageFlags as Stage};
        let (copies, shader) = (Stage::TRANSFER, Stage::COMPUTE_SHADER);
        let on = &self.device;
        // SAFETY: this function's contract, for everything here.
        unsafe {
            // the last picture was worked on in the same two buffers
            let written = Access::TRANSFER_WRITE | Access::SHADER_WRITE;
            self.barrier(
                commands,
                copies | shader,
                written,
                copies | shader,
                written,
                &[],
            );
            let all = copy(self.settings.row * 4, self.settings.picture);
            let general = vk::ImageLayout::GENERAL;
            on.cmd_copy_image_to_buffer(commands, brightness, general, self.samples.buffer, &[all]);
            self.barrier(
                commands,
                copies,
                Access::TRANSFER_WRITE,
                shader,
                Access::SHADER_READ,
                &[],
            );

            let compute = vk::PipelineBindPoint::COMPUTE;
            on.cmd_bind_pipeline(commands, compute, self.pipeline);
            let buffers = [&self.samples, &self.map].map(|b| {
                [vk::DescriptorBufferInfo::default()
                    .buffer(b.buffer)
                    .range(vk::WHOLE_SIZE)]
            });
            let writes = [0, 1].map(|n| {
                vk::WriteDescriptorSet::default()
                    .dst_binding(n as u32)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(&buffers[n])
            });
            (self.push).cmd_push_descriptor_set(commands, compute, self.layout, 0, &writes);
            let (stage, bytes) = (vk::ShaderStageFlags::COMPUTE, self.settings.bytes());
            on.cmd_push_constants(commands, self.layout, stage, 0, &bytes);
            let [across, down] =
                [self.settings.map_row, self.form.size.height].map(|side| side.div_ceil(GROUP));
            on.cmd_dispatch(commands, across, down, 1);

            let into = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
            let fresh = of_image(map, vk::ImageLayout::UNDEFINED, into)
                .dst_access_mask(Access::TRANSFER_WRITE);
            self.barrier(
                commands,
                shader,
                Access::SHADER_WRITE,
                copies,
                Access::TRANSFER_READ,
                &[fresh],
            );
            let size = [self.form.size.width, self.form.size.height];
            let all = copy(self.settings.map_row * self.form.in_word, size);
            on.cmd_copy_buffer_to_image(commands, self.map.buffer, map, into, &[all]);
            // the next to use it waits for a semaphore, which takes over what was written
            let done = of_image(map, into, after).src_access_mask(Access::TRANSFER_WRITE);
            self.barrier(
                commands,
                copies,
                Access::empty(),
                copies,
                Access::empty(),
                &[done],
            );
        }
    }

    /// What is written in `from` is seen in `to`.
    unsafe fn barrier(
        &self,
        commands: vk::CommandBuffer,
        from: vk::PipelineStageFlags,
        written: vk::AccessFlags,
        to: vk::PipelineStageFlags,
        seen: vk::AccessFlags,
        images: &[vk::ImageMemoryBarrier<'_>],
    ) {
        let all = [vk::MemoryBarrier::default()
            .src_access_mask(written)
            .dst_access_mask(seen)];
        let flags = vk::DependencyFlags::empty();
        // SAFETY: `record`'s contract.
        unsafe {
            (self.device).cmd_pipeline_barrier(commands, from, to, flags, &all, &[], images);
        }
    }
}

impl Drop for Mapper {
    fn drop(&mut self) {
        // SAFETY: ours alone, and the card is done with them, by `new`'s contract.
        unsafe {
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.layout, None);
            (self.device).destroy_descriptor_set_layout(self.bindings, None);
        }
    }
}

/// Between an image of this size and a buffer with so many bytes in a row, one for each place.
fn copy(row: u32, [width, height]: [u32; 2]) -> vk::BufferImageCopy {
    let layers = vk::ImageSubresourceLayers::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .layer_count(1);
    vk::BufferImageCopy::default()
        .buffer_row_length(row)
        .image_subresource(layers)
        .image_extent(vk::Extent2D { width, height }.into())
}

fn of_image(
    image: vk::Image,
    from: vk::ImageLayout,
    to: vk::ImageLayout,
) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .image(image)
        .subresource_range(card_share::vulkan::Plane::RANGE)
        .old_layout(from)
        .new_layout(to)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
}

/// A buffer on the card. Destroyed on drop, so only when the card is done with it.
struct OwnBuffer {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    device: ash::Device,
}

impl OwnBuffer {
    /// # Safety
    /// A live device of `physical` and `instance`, which outlives this value.
    unsafe fn new(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
        bytes: u64,
        usage: vk::BufferUsageFlags,
    ) -> Result<Self, EncodeError> {
        let info = vk::BufferCreateInfo::default().size(bytes).usage(usage);
        // SAFETY: the caller's contract, here and below.
        let buffer = unsafe { device.create_buffer(&info, None) }
            .map_err(EncodeError::of("vkCreateBuffer"))?;
        let mut own = Self {
            buffer,
            memory: vk::DeviceMemory::null(),
            device: device.clone(),
        };
        // SAFETY: a live buffer; the memory is what it needs, and it is bound once.
        unsafe {
            let needs = device.get_buffer_memory_requirements(buffer);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(needs.size)
                .memory_type_index(on_card(instance, physical, &needs)?);
            own.memory = (device.allocate_memory(&info, None))
                .map_err(EncodeError::of("vkAllocateMemory"))?;
            (device.bind_buffer_memory(buffer, own.memory, 0))
                .map_err(EncodeError::of("vkBindBufferMemory"))?;
        }
        Ok(own)
    }
}

impl Drop for OwnBuffer {
    fn drop(&mut self) {
        // SAFETY: ours alone, and the card is done with it.
        unsafe {
            self.device.destroy_buffer(self.buffer, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

#[cfg(test)]
#[path = "map_tests.rs"]
mod tests;
