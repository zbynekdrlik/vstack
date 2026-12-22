//! Pictures that say their number: drawn into a writer's slots, copied back by a reader and looked
//! at.
#![allow(dead_code)] // each of the three programs uses a part

use card_share::vulkan::ash::vk;
use card_share::vulkan::{CardPictures, CardWriter, Plane};
use card_share::{Picture, ShareSpec};

use crate::gpu::{Ballast, Gpu, HostBuffer, LIMIT};

/// What a plane's pixels hold in a picture of one colour: picture `n` can be told from the pictures
/// before and after it in every channel.
fn codes(n: u64, plane: usize, bytes: usize) -> Vec<u8> {
    let all = [n % 251, n * 7 % 241, n / 251 % 239 + n % 2, n * 13 % 233];
    let first = if plane == 0 { 0 } else { 1 };
    all[first..first + bytes].iter().map(|c| *c as u8).collect()
}

/// A picture that is different at every place, so a plane read with a wrong size or order shows.
fn pattern(n: u64, plane: usize, bytes: usize, plane_width: usize, at: usize) -> u8 {
    let (x, y) = (at % (plane_width * bytes), at / (plane_width * bytes));
    (x * 3 + y * 7 + plane * 101 + n as usize * 31) as u8
}

fn bytes_per_pixel(format: vk::Format) -> usize {
    match format {
        vk::Format::R8_UNORM => 1,
        vk::Format::R8G8_UNORM => 2,
        vk::Format::R8G8B8A8_UNORM | vk::Format::B8G8R8A8_UNORM => 4,
        other => panic!("{other:?}"),
    }
}

fn plane_len(p: &Plane) -> usize {
    p.extent.width as usize * p.extent.height as usize * bytes_per_pixel(p.format)
}

/// Where each plane lies in a buffer that holds one after the other, and how long all are.
fn regions(planes: &[Plane]) -> (Vec<vk::BufferImageCopy>, usize) {
    let mut at = 0;
    let regions = planes
        .iter()
        .map(|p| {
            let layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1);
            let region = vk::BufferImageCopy::default()
                .buffer_offset(at as u64)
                .image_subresource(layers)
                .image_extent(p.extent.into());
            at += plane_len(p).next_multiple_of(4);
            region
        })
        .collect();
    (regions, at)
}

/// What picture to draw, and what goes wrong with it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// One colour, [`codes`].
    Plain,
    /// [`pattern`].
    Pattern,
    /// Plain, but its work waits on the card for something that never comes.
    Blocked,
    /// Plain, after some seconds of other work in the same submit.
    Late,
}

/// Draws a writer's pictures.
pub struct Painter<'a> {
    gpu: &'a Gpu,
    /// For each slot its commands and the value they signal.
    slots: Vec<(vk::CommandBuffer, u64)>,
    upload: Option<HostBuffer>,
    ballast: Option<Ballast>,
    /// What a [`How::Blocked`] picture waits for.
    never: vk::Semaphore,
}

impl Drop for Painter<'_> {
    /// The driver waits for all work at the end of the process, so let the blocked one go. And leave
    /// nothing: a test counts what is open.
    fn drop(&mut self) {
        let info = vk::SemaphoreSignalInfo::default()
            .semaphore(self.never)
            .value(1);
        let device = &self.gpu.device;
        // SAFETY: this painter's own objects, unused once the device is idle.
        unsafe {
            let _ = device.signal_semaphore(&info);
            let _ = device.device_wait_idle();
            device.destroy_semaphore(self.never, None);
            for (commands, _) in &self.slots {
                device.free_command_buffers(self.gpu.pool, &[*commands]);
            }
        }
    }
}

impl<'a> Painter<'a> {
    pub fn new(gpu: &'a Gpu, slots: usize) -> Self {
        Self {
            gpu,
            slots: (0..slots).map(|_| (gpu.commands(), 0)).collect(),
            upload: None,
            ballast: None,
            never: gpu.timeline(),
        }
    }

    /// Draw and offer picture `n`, the writer's next.
    pub fn draw(&mut self, w: &mut CardWriter, n: u64, how: How, grid_ns: impl FnOnce() -> i64) {
        let gpu = self.gpu;
        let drawing = w.begin();
        let slot = &mut self.slots[drawing.slot()];
        let commands = slot.0;
        assert!(w.wait_finished(slot.1, LIMIT).expect("wait"), "the card");
        slot.1 = drawing.signal();
        gpu.begin(commands);
        if how == How::Late {
            let ballast = self.ballast.get_or_insert_with(|| Ballast::new(gpu));
            ballast.record(gpu, commands, 10_000);
        }
        // SAFETY: `commands` is being recorded for this device's queue family.
        unsafe { w.record_begin(commands, &drawing) };
        let general = vk::ImageLayout::GENERAL;
        let planes = drawing.planes();
        if how == How::Pattern {
            let (regions, len) = regions(planes);
            let upload = self.upload.get_or_insert_with(|| HostBuffer::new(gpu, len));
            // the buffer is shared by the slots, so the one before has to be through
            assert!(w.wait_finished(n - 1, LIMIT).expect("wait"), "the card");
            for (i, (p, r)) in planes.iter().zip(&regions).enumerate() {
                let bytes = bytes_per_pixel(p.format);
                let to = &mut upload.bytes()[r.buffer_offset as usize..][..plane_len(p)];
                for (at, b) in to.iter_mut().enumerate() {
                    *b = pattern(n, i, bytes, p.extent.width as usize, at);
                }
                let (from, region) = (upload.buffer, std::slice::from_ref(r));
                // SAFETY: as above; the buffer holds every region.
                unsafe {
                    gpu.device
                        .cmd_copy_buffer_to_image(commands, from, p.image, general, region)
                };
            }
        } else {
            for (i, p) in planes.iter().enumerate() {
                let mut colour = [0.0; 4];
                let codes = codes(n, i, bytes_per_pixel(p.format));
                for (c, code) in colour.iter_mut().zip(codes) {
                    *c = f32::from(code) / 255.0;
                }
                let colour = vk::ClearColorValue { float32: colour };
                // SAFETY: as above.
                unsafe {
                    gpu.device.cmd_clear_color_image(
                        commands,
                        p.image,
                        general,
                        &colour,
                        &[Plane::RANGE],
                    )
                };
            }
        }
        // SAFETY: as above.
        unsafe { w.record_end(commands, &drawing, gpu.family) };
        let never = (how == How::Blocked).then_some((self.never, 1));
        let signal = Some((w.timeline(), drawing.signal()));
        gpu.submit(commands, never, signal, vk::Fence::null());
        assert_eq!(w.commit(drawing, grid_ns()).expect("commit"), n);
    }
}

/// Copies pictures to the CPU and looks at them.
pub struct Copier<'a> {
    gpu: &'a Gpu,
    commands: vk::CommandBuffer,
    fence: vk::Fence,
    to: vk::Buffer,
    /// `to` for the CPU, unless it is on the card.
    seen: Option<HostBuffer>,
    ballast: Option<Ballast>,
}

impl<'a> Copier<'a> {
    pub fn new(gpu: &'a Gpu, spec: &ShareSpec) -> Self {
        let to = HostBuffer::new(gpu, Self::len(spec));
        Self::with(gpu, to.buffer, Some(to))
    }

    /// Copies that stay on the card and are not looked at.
    pub fn on_card(gpu: &'a Gpu, spec: &ShareSpec) -> Self {
        let on_card = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let (to, _) = gpu.buffer(Self::len(spec) as u64, on_card);
        Self::with(gpu, to, None)
    }

    /// No format has more than four bytes a pixel; the rest is for the rounding.
    fn len(spec: &ShareSpec) -> usize {
        spec.width as usize * spec.height as usize * 4 + 8
    }

    fn with(gpu: &'a Gpu, to: vk::Buffer, seen: Option<HostBuffer>) -> Self {
        Self {
            gpu,
            commands: gpu.commands(),
            fence: gpu.fence(),
            to,
            seen,
            ballast: None,
        }
    }

    /// Submit a copy of `picture`, behind `ballast` times [`Ballast`]'s work.
    pub fn start(&mut self, pictures: &CardPictures, picture: &Picture, ballast: u32) {
        let gpu = self.gpu;
        gpu.begin(self.commands);
        let read = vk::AccessFlags::TRANSFER_READ;
        let stage = vk::PipelineStageFlags::TRANSFER;
        // SAFETY: `commands` is being recorded for this device's queue family.
        unsafe { pictures.record_acquire(self.commands, picture, gpu.family, stage, read) };
        if ballast > 0 {
            let b = self.ballast.get_or_insert_with(|| Ballast::new(gpu));
            b.record(gpu, self.commands, ballast);
        }
        let planes = pictures.planes(picture);
        assert!(!planes.is_empty());
        let (regions, _) = regions(&planes);
        for (p, r) in planes.iter().zip(&regions) {
            let (general, region) = (vk::ImageLayout::GENERAL, std::slice::from_ref(r));
            // SAFETY: as above; the buffer holds every region.
            unsafe {
                gpu.device.cmd_copy_image_to_buffer(
                    self.commands,
                    p.image,
                    general,
                    self.to,
                    region,
                )
            };
        }
        gpu.submit(self.commands, None, None, self.fence);
    }

    /// Wait until the copy is there.
    pub fn wait(&self) {
        self.gpu.wait(self.fence);
    }

    /// [`Copier::wait`], and whether it is picture `n`, whole.
    pub fn finish(&mut self, pictures: &CardPictures, picture: &Picture, n: u64, how: How) -> bool {
        self.wait();
        let planes = pictures.planes(picture);
        let (regions, _) = regions(&planes);
        let bytes = self.seen.as_mut().expect("a copy for the CPU").bytes();
        planes.iter().zip(&regions).enumerate().all(|(i, (p, r))| {
            let got = &bytes[r.buffer_offset as usize..][..plane_len(p)];
            let (width, per) = (p.extent.width as usize, bytes_per_pixel(p.format));
            if how == How::Pattern {
                let mut all = got.iter().enumerate();
                all.all(|(at, b)| *b == pattern(n, i, per, width, at))
            } else {
                let row = codes(n, i, per).repeat(width);
                got.chunks_exact(row.len()).all(|r| r == row)
            }
        })
    }
}

/// One plane of four bytes a pixel, tightly packed, is [`pattern`] `n`.
pub fn is_pattern(bytes: &[u8], n: u64, width: u32) -> bool {
    let mut all = bytes.iter().enumerate();
    all.all(|(at, b)| *b == pattern(n, 0, 4, width as usize, at))
}

/// Fill a new image with [`pattern`] `n` and give it away to a program that knows nothing of ours.
pub fn upload_pattern(gpu: &Gpu, plane: &Plane, n: u64) {
    let (regions, len) = regions(&[*plane]);
    let mut from = HostBuffer::new(gpu, len);
    let (width, per) = (plane.extent.width as usize, bytes_per_pixel(plane.format));
    for (at, b) in from.bytes().iter_mut().enumerate() {
        *b = pattern(n, 0, per, width, at);
    }
    let (commands, fence) = (gpu.commands(), gpu.fence());
    gpu.begin(commands);
    let (top, copy) = (
        vk::PipelineStageFlags::TOP_OF_PIPE,
        vk::PipelineStageFlags::TRANSFER,
    );
    let bottom = vk::PipelineStageFlags::BOTTOM_OF_PIPE;
    let general = vk::ImageLayout::GENERAL;
    let first = vk::ImageMemoryBarrier::default()
        .image(plane.image)
        .subresource_range(Plane::RANGE)
        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .new_layout(general)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
    let last = first
        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
        .dst_access_mask(vk::AccessFlags::empty())
        .old_layout(general)
        .src_queue_family_index(gpu.family)
        .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT);
    let none = vk::DependencyFlags::empty();
    // SAFETY: `commands` is being recorded; the buffer holds the region.
    unsafe {
        let d = &gpu.device;
        d.cmd_pipeline_barrier(commands, top, copy, none, &[], &[], &[first]);
        d.cmd_copy_buffer_to_image(commands, from.buffer, plane.image, general, &regions);
        d.cmd_pipeline_barrier(commands, copy, bottom, none, &[], &[], &[last]);
    }
    gpu.submit(commands, None, None, fence);
    gpu.wait(fence);
}

/// Copy an image in `GENERAL` to the CPU, after what `first` records.
pub fn image_to_buffer(gpu: &Gpu, plane: &Plane, first: impl FnOnce(vk::CommandBuffer)) -> Vec<u8> {
    let (regions, len) = regions(&[*plane]);
    let mut to = HostBuffer::new(gpu, len);
    let (commands, fence) = (gpu.commands(), gpu.fence());
    gpu.begin(commands);
    first(commands);
    let general = vk::ImageLayout::GENERAL;
    // SAFETY: `commands` is being recorded; the buffer holds the region.
    unsafe {
        gpu.device
            .cmd_copy_image_to_buffer(commands, plane.image, general, to.buffer, &regions)
    };
    gpu.submit(commands, None, None, fence);
    gpu.wait(fence);
    to.bytes().to_vec()
}
