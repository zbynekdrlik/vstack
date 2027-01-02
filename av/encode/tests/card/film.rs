//! The scene on the card: the pictures lie ready in memory both sides see, and are copied into
//! whatever images a program has.
#![allow(dead_code)] // each of the programs uses a part

use card_encode::vulkan::{EncodeDevice, MapFeature, Requirements};
use card_share::vulkan::ash::vk;
use card_share::vulkan::{shapes, Plane, REQUIRED_EXTENSIONS};
use card_share::{PixelFormat, ShareSpec, MIN_SLOTS};

use crate::gpu::{the_card, Gpu, HostBuffer, LIMIT};
use crate::scene;

/// A device with everything the encoder asks for, and with a queue for this program beside its own.
/// Its broadcasts have maps where the card takes them.
pub fn encoding() -> (Gpu, EncodeDevice) {
    let (gpu, plain, mapped) = with_and_without_maps();
    (gpu, mapped.unwrap_or(plain))
}

/// The device of [`encoding`] as one whose program knows nothing of maps, and as one that has them.
pub fn with_and_without_maps() -> (Gpu, EncodeDevice, Option<EncodeDevice>) {
    let (gpu, queue) = encoding_gpu();
    // SAFETY: made with what `Requirements` says, never destroyed, and that queue is the encoder's.
    let device = unsafe { EncodeDevice::new(&gpu.instance, gpu.physical, &gpu.device, queue) };
    let device = device.expect("the program's device");
    // SAFETY: the card belongs to the instance.
    let needs = unsafe { Requirements::of(&gpu.instance, gpu.physical) }.expect("as before");
    let has = !needs.map_extensions.is_empty();
    // SAFETY: `encoding_gpu` turned on all that maps need.
    let mapped = has.then(|| unsafe { device.clone().with_maps() });
    (gpu, device, mapped)
}

/// The device, and the encoder's queue of the family that copies. AMD's cards have only one of these,
/// so there it is this program's too: that is safe in a test that uses both from one thread.
pub fn encoding_gpu() -> (Gpu, u32) {
    let card = the_card();
    // SAFETY: the card belongs to the instance.
    let needs = unsafe { Requirements::of(&card.1, card.2) }.expect("a card that encodes");
    let maps = &needs.map_extensions[..];
    let extensions = [&needs.extensions[..], maps, &REQUIRED_EXTENSIONS].concat();
    let mut feature = MapFeature::default();
    let mut sync = vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
    let mut ycbcr =
        vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default().sampler_ycbcr_conversion(true);
    let mut full =
        vk::PhysicalDeviceYcbcr2Plane444FormatsFeaturesEXT::default().ycbcr2plane444_formats(true);
    let mut features = vk::PhysicalDeviceFeatures2::default()
        .push_next(&mut sync)
        .push_next(&mut ycbcr)
        .push_next(&mut full);
    if !maps.is_empty() {
        features = features.push_next(&mut feature);
    }
    // SAFETY: the card belongs to the instance.
    let families = unsafe { card.1.get_physical_device_queue_family_properties(card.2) };
    let copies = families[needs.copy_family as usize].queue_count.min(2);
    let queues = [
        (needs.copy_family, copies as usize),
        (needs.encode_family, 1),
    ];
    let gpu = Gpu::make(card, &queues, &extensions, &mut features);
    (gpu, copies - 1)
}

/// The scene's pictures in one format.
pub struct Film(Vec<HostBuffer>);

impl Film {
    pub fn new(gpu: &Gpu, format: PixelFormat, width: u32, height: u32) -> Self {
        Self::of(gpu, format, width, height, scene::LENGTH)
    }

    /// The first picture alone: making all of them takes long when they are large.
    pub fn still(gpu: &Gpu, format: PixelFormat, width: u32, height: u32) -> Self {
        Self::of(gpu, format, width, height, 1)
    }

    fn of(gpu: &Gpu, format: PixelFormat, width: u32, height: u32, length: u64) -> Self {
        let picture = |n| scene::picture(format, width as usize, height as usize, n);
        Self::of_pictures(gpu, (0..length).map(picture))
    }

    /// Each picture is its planes, as they lie in the images.
    pub fn of_pictures(gpu: &Gpu, pictures: impl Iterator<Item = Vec<Vec<u8>>>) -> Self {
        let picture = |planes: Vec<Vec<u8>>| {
            let len = planes.iter().map(|p| p.len().next_multiple_of(4)).sum();
            let mut buffer = HostBuffer::new(gpu, len);
            let mut rest = buffer.bytes();
            for plane in planes {
                let (to, more) = rest.split_at_mut(plane.len().next_multiple_of(4));
                to[..plane.len()].copy_from_slice(&plane);
                rest = more;
            }
            buffer
        };
        Self(pictures.map(picture).collect())
    }

    /// Pictures no encoder can make small.
    pub fn noise(gpu: &Gpu, format: PixelFormat, width: u32, height: u32) -> Self {
        let mut film = Self::new(gpu, format, width, height);
        let mut state = 1u32;
        for buffer in &mut film.0 {
            for b in buffer.bytes() {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                *b = b.saturating_add((state >> 9) as u8 / 32);
            }
        }
        film
    }

    /// 4:2:2 pictures whose rows of colour are 100 and 140 by turns.
    pub fn striped(gpu: &Gpu, width: u32, height: u32) -> Self {
        let mut film = Self::new(gpu, PixelFormat::Yuv422, width, height);
        let (row, luma) = (width as usize, (width * height) as usize);
        for buffer in &mut film.0 {
            for (at, b) in buffer.bytes()[luma..].iter_mut().enumerate() {
                *b = [100, 140][at / row % 2];
            }
        }
        film
    }

    /// 4:2:2 pictures whose samples of colour are 100 and 140 by turns, across and down.
    pub fn chequered(gpu: &Gpu, width: u32, height: u32) -> Self {
        let mut film = Self::new(gpu, PixelFormat::Yuv422, width, height);
        let (row, luma) = (width as usize, (width * height) as usize);
        for buffer in &mut film.0 {
            for (at, b) in buffer.bytes()[luma..].iter_mut().enumerate() {
                *b = [100, 140][(at / row + at % row / 2) % 2];
            }
        }
        film
    }

    /// Record the copy of picture `n` into images in `GENERAL`.
    pub fn record(&self, gpu: &Gpu, commands: vk::CommandBuffer, planes: &[Plane], n: u64) {
        let from = self.0[n as usize % self.0.len()].buffer;
        let mut at = 0;
        for p in planes {
            let bytes = match p.format {
                vk::Format::R8_UNORM => 1,
                vk::Format::R8G8_UNORM => 2,
                _ => 4,
            };
            let layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1);
            let region = vk::BufferImageCopy::default()
                .buffer_offset(at)
                .image_subresource(layers)
                .image_extent(p.extent.into());
            let len = u64::from(p.extent.width) * u64::from(p.extent.height) * bytes;
            at += len.next_multiple_of(4);
            // SAFETY: `commands` is being recorded, the buffer holds the region.
            unsafe {
                gpu.device.cmd_copy_buffer_to_image(
                    commands,
                    from,
                    p.image,
                    vk::ImageLayout::GENERAL,
                    &[region],
                )
            };
        }
    }
}

/// Images of the program's own, for one picture at a time.
pub struct Canvas<'a> {
    gpu: &'a Gpu,
    pub planes: Vec<Plane>,
    memory: Vec<vk::DeviceMemory>,
    commands: vk::CommandBuffer,
    /// Goes up with each drawing.
    pub drawn: vk::Semaphore,
    pub value: u64,
}

impl<'a> Canvas<'a> {
    pub fn new(gpu: &'a Gpu, format: PixelFormat, width: u32, height: u32) -> Self {
        let spec = ShareSpec {
            width,
            height,
            format,
            slots: MIN_SLOTS,
        };
        let mut memory = Vec::new();
        let planes = shapes(&spec).expect("the planes").into_iter().map(|s| {
            let usage = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
            let info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(s.format)
                .extent(s.extent.into())
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .usage(usage);
            // SAFETY: plain creation on a live device; every handle comes from the call before.
            let image = unsafe {
                let image = gpu.device.create_image(&info, None).expect("an image");
                let needs = gpu.device.get_image_memory_requirements(image);
                let info = vk::MemoryAllocateInfo::default()
                    .allocation_size(needs.size)
                    .memory_type_index(
                        gpu.memory_type(&needs, vk::MemoryPropertyFlags::DEVICE_LOCAL),
                    );
                let m = gpu.device.allocate_memory(&info, None).expect("memory");
                gpu.device.bind_image_memory(image, m, 0).expect("bind");
                memory.push(m);
                image
            };
            Plane {
                image,
                format: s.format,
                extent: s.extent,
            }
        });
        let planes = planes.collect();
        Self {
            gpu,
            planes,
            memory,
            commands: gpu.commands(),
            drawn: gpu.timeline(),
            value: 0,
        }
    }

    /// Submit the drawing of picture `n`. The drawing before has to be read by then.
    pub fn draw(&mut self, film: &Film, n: u64) {
        self.wait();
        let (gpu, commands) = (self.gpu, self.commands);
        gpu.begin(commands);
        let barriers: Vec<_> = self
            .planes
            .iter()
            .map(|p| {
                vk::ImageMemoryBarrier::default()
                    .image(p.image)
                    .subresource_range(Plane::RANGE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            })
            .collect();
        let copy = vk::PipelineStageFlags::TRANSFER;
        let none = vk::DependencyFlags::empty();
        // SAFETY: `commands` is being recorded; the images are ours and unused.
        unsafe {
            gpu.device
                .cmd_pipeline_barrier(commands, copy, copy, none, &[], &[], &barriers)
        };
        film.record(gpu, commands, &self.planes, n);
        self.value += 1;
        let signal = Some((self.drawn, self.value));
        gpu.submit(commands, None, signal, vk::Fence::null());
    }

    /// Wait until the last drawing is there.
    pub fn wait(&self) {
        let (semaphores, values) = ([self.drawn], [self.value]);
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        // SAFETY: a live timeline semaphore of this device.
        let waited = unsafe {
            let within = LIMIT.as_nanos() as u64;
            self.gpu.device.wait_semaphores(&info, within)
        };
        waited.expect("the card draws");
    }
}

impl Drop for Canvas<'_> {
    fn drop(&mut self) {
        let device = &self.gpu.device;
        // SAFETY: this canvas's own objects, unused once the device is idle; no other thread
        // submits while a test cleans up.
        unsafe {
            let _ = device.device_wait_idle();
            device.destroy_semaphore(self.drawn, None);
            device.free_command_buffers(self.gpu.pool, &[self.commands]);
            for (p, m) in self.planes.iter().zip(&self.memory) {
                device.destroy_image(p.image, None);
                device.free_memory(*m, None);
            }
        }
    }
}
