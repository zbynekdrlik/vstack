//! The work on the copy queue: a picture's planes into the image the encoder reads.

use std::time::Duration;

use card_share::vulkan::ash::vk::{self, Handle};
use card_share::vulkan::{shapes, Plane, Shape};
use card_share::{ShareSpec, MIN_SLOTS};
use pfash::vk as pfvk;
use pfash::vk::Handle as _;
use pixelforge::{Handoff, SourceImage};

use super::image::OwnImage;
use super::map::{Form, Mapper, READ_BY_ENCODER};
use super::{EncodeDevice, EncodeError};
use crate::settings::Way;
use crate::Settings;

/// One more than the library encodes at once, so the CPU can prepare one meanwhile.
const TURNS: usize = 3;

/// The program's image: read only after the point of a timeline semaphore, when it names one.
pub(super) struct Input<'a> {
    pub planes: &'a [Plane],
    pub after: Option<(vk::Semaphore, u64)>,
}

/// Where a picture is copied to.
#[derive(Clone, Copy)]
pub(super) enum Target {
    /// The library's current input image, and its map when the stream has maps.
    Encoder {
        image: vk::Image,
        map: Option<vk::Image>,
    },
    /// An image of ours that the library converts, see [`Loader::between`].
    Between,
}

/// An RGBA picture's stop on its way to the library's converter, which reads it after we have
/// already gone on.
struct Between {
    /// Its drop waits for the library's last read. `None` = [`Loader::forget_encoder`].
    source: Option<SourceImage>,
    image: OwnImage,
}

/// Where the colour of a 4:2:2 picture gets the size that the stream has.
struct Resized {
    image: OwnImage,
    shape: Shape,
    filter: vk::Filter,
}

struct Turn {
    commands: vk::CommandBuffer,
    /// What its last work signals.
    value: u64,
    between: Option<Between>,
}

pub(super) struct Loader {
    turns: Vec<Turn>,
    resized: Option<Resized>,
    /// Of a stream with maps.
    mapper: Option<Mapper>,
    /// The planes of a picture with the settings.
    shapes: Vec<Shape>,
    pool: vk::CommandPool,
    /// Signalled by each load, one up from the last.
    pub timeline: vk::Semaphore,
    value: u64,
    device: EncodeDevice,
}

impl Loader {
    /// `maps` is their form, when the stream has maps.
    pub fn new(
        device: &EncodeDevice,
        settings: &Settings,
        maps: Option<Form>,
    ) -> Result<Self, EncodeError> {
        let way = settings.way()?;
        let spec = ShareSpec {
            width: settings.width,
            height: settings.height,
            format: settings.input,
            slots: MIN_SLOTS,
        };
        let shapes = shapes(&spec).map_err(|e| EncodeError::Unsupported(e.to_string()))?;
        let on = &device.0.device;
        let mut kind =
            vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
        // SAFETY: a live device. From here on the drop of `loader` cleans up.
        let timeline = unsafe { on.create_semaphore(&info, None) }
            .map_err(EncodeError::of("vkCreateSemaphore"))?;
        let mut loader = Self {
            turns: Vec::new(),
            resized: None,
            mapper: None,
            shapes,
            pool: vk::CommandPool::null(),
            timeline,
            value: 0,
            device: device.clone(),
        };
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(device.0.family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        // SAFETY: as above.
        loader.pool = unsafe { on.create_command_pool(&info, None) }
            .map_err(EncodeError::of("vkCreateCommandPool"))?;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(loader.pool)
            .command_buffer_count(TURNS as u32);
        // SAFETY: as above.
        let commands = unsafe { on.allocate_command_buffers(&info) }
            .map_err(EncodeError::of("vkAllocateCommandBuffers"))?;
        for commands in commands {
            let between = match way {
                Way::Convert => Some(Between::new(device, loader.shapes[0])?),
                _ => None,
            };
            loader.turns.push(Turn {
                commands,
                value: 0,
                between,
            });
        }
        if let Some(filter) = filter(way) {
            let usage = vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC;
            let shape = resized(way, loader.shapes[1]);
            loader.resized = Some(Resized {
                image: OwnImage::new(device, shape.format, shape.extent, usage)?,
                shape,
                filter,
            });
        }
        if let Some(form) = maps {
            let (inner, picture) = (&device.0, loader.shapes[0].extent);
            // SAFETY: a live device with everything that `Requirements` says. The loader keeps it,
            // and its drop waits for the work.
            let mapper =
                unsafe { Mapper::new(&inner.instance, inner.physical, on, picture, form)? };
            loader.mapper = Some(mapper);
        }
        Ok(loader)
    }

    pub fn has_maps(&self) -> bool {
        self.mapper.is_some()
    }

    /// Whether these are the planes of a picture with the settings.
    pub fn check(&self, planes: &[Plane]) -> Result<(), EncodeError> {
        let same = |(p, s): (&Plane, &Shape)| p.format == s.format && p.extent == s.extent;
        if planes.len() != self.shapes.len() {
            return Err(EncodeError::BadPlanes("not as many as the format has"));
        }
        if !planes.iter().zip(&self.shapes).all(same) {
            return Err(EncodeError::BadPlanes("another format or size"));
        }
        Ok(())
    }

    /// Submit the picture's copy into `target`. `first` records what takes the program's images
    /// over. Gives the value [`Loader::timeline`] has when the program's images are read.
    ///
    /// # Safety
    /// The planes are live images of this device in `GENERAL` that passed [`Loader::check`], and
    /// an image in `target` is in `VIDEO_ENCODE_SRC`, with a map of the form that `new` was told.
    pub unsafe fn load(
        &mut self,
        from: Input<'_>,
        target: Target,
        first: impl FnOnce(vk::CommandBuffer),
    ) -> Result<u64, EncodeError> {
        let value = self.value + 1;
        let turn = value as usize % TURNS;
        self.wait(self.turns[turn].value, None)?;
        let between = match (target, &self.turns[turn].between) {
            (Target::Encoder { .. }, _) => None,
            (Target::Between, Some(between)) => {
                if let Some(source) = &between.source {
                    source.wait_released().map_err(EncodeError::library)?;
                }
                Some(between.image.image)
            }
            (Target::Between, None) => return Err(EncodeError::BadPlanes("not RGBA")),
        };
        let commands = self.turns[turn].commands;
        let on = &self.device.0.device;
        let info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the turn's last work has finished, and nothing below returns before its end.
        unsafe { on.begin_command_buffer(commands, &info) }
            .map_err(EncodeError::of("vkBeginCommandBuffer"))?;
        first(commands);
        // SAFETY: this function's contract; the library is done with the image between.
        unsafe {
            match (target, between) {
                (Target::Encoder { image, map }, _) => {
                    self.copy_to_encoder(commands, from.planes, image);
                    if let (Some(mapper), Some(map)) = (&self.mapper, map) {
                        mapper.record(commands, from.planes[0].image, map, READ_BY_ENCODER);
                    }
                }
                (Target::Between, Some(to)) => self.copy_to_between(commands, from.planes, to),
                (Target::Between, None) => {}
            }
        }
        // SAFETY: recorded from its beginning, above.
        unsafe { on.end_command_buffer(commands) }
            .map_err(EncodeError::of("vkEndCommandBuffer"))?;

        let (waits, wait_values): (Vec<_>, Vec<_>) = from.after.into_iter().unzip();
        let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
        let (signals, values) = ([self.timeline], [value]);
        let mut points = vk::TimelineSemaphoreSubmitInfo::default()
            .wait_semaphore_values(&wait_values)
            .signal_semaphore_values(&values);
        let commands = [commands];
        let info = vk::SubmitInfo::default()
            .command_buffers(&commands)
            .wait_semaphores(&waits)
            .wait_dst_stage_mask(&stages[..waits.len()])
            .signal_semaphores(&signals)
            .push_next(&mut points);
        // SAFETY: everything is this device's and lives until the value is reached.
        unsafe { self.device.submit(&info)? };
        self.value = value;
        self.turns[turn].value = value;
        Ok(value)
    }

    /// Where the last picture is that has to be converted.
    pub fn between(&self) -> Option<&SourceImage> {
        let turn = &self.turns[self.value as usize % TURNS];
        turn.between.as_ref()?.source.as_ref()
    }

    /// Before the library's encoder goes: its images know when it was done with them by semaphores
    /// that go with it, and look there when they are dropped. The memory stays, the library can
    /// still be reading it.
    pub fn forget_encoder(&mut self) {
        for between in self.turns.iter_mut().filter_map(|t| t.between.as_mut()) {
            between.source = None;
        }
    }

    unsafe fn copy_to_between(&self, commands: vk::CommandBuffer, from: &[Plane], to: vk::Image) {
        // SAFETY: `load`'s contract, and `to` is ours.
        unsafe {
            self.turn_over(commands, &[(to, vk::ImageLayout::UNDEFINED, WRITTEN)]);
            self.copy(commands, &from[0], to, vk::ImageAspectFlags::COLOR);
            self.turn_over(commands, &[(to, WRITTEN, vk::ImageLayout::GENERAL)]);
        }
    }

    unsafe fn copy_to_encoder(&self, commands: vk::CommandBuffer, from: &[Plane], to: vk::Image) {
        const ENCODER: vk::ImageLayout = vk::ImageLayout::VIDEO_ENCODE_SRC_KHR;
        const READ: vk::ImageLayout = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let mut colour = from[1];
        // not from UNDEFINED: the library cleared the rows below the picture once
        let mut images = vec![(to, ENCODER, WRITTEN)];
        // SAFETY: `load`'s contract, and `resized` is ours: its last use is before this on the queue.
        unsafe {
            if let Some(resized) = &self.resized {
                let image = resized.image.image;
                images.push((image, vk::ImageLayout::UNDEFINED, WRITTEN));
                self.turn_over(commands, &images);
                self.blit(commands, &colour, resized);
                self.turn_over(commands, &[(image, WRITTEN, READ)]);
                colour = Plane {
                    image,
                    format: resized.shape.format,
                    extent: resized.shape.extent,
                };
            } else {
                self.turn_over(commands, &images);
            }
            self.copy(commands, &from[0], to, vk::ImageAspectFlags::PLANE_0);
            self.copy(commands, &colour, to, vk::ImageAspectFlags::PLANE_1);
            self.turn_over(commands, &[(to, WRITTEN, ENCODER)]);
        }
    }

    /// The layout a plane is read in.
    fn read_layout(&self, plane: &Plane) -> vk::ImageLayout {
        match &self.resized {
            Some(resized) if resized.image.image == plane.image => {
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL
            }
            _ => vk::ImageLayout::GENERAL,
        }
    }

    unsafe fn copy(
        &self,
        commands: vk::CommandBuffer,
        from: &Plane,
        to: vk::Image,
        aspect: vk::ImageAspectFlags,
    ) {
        let region = vk::ImageCopy::default()
            .src_subresource(layers(vk::ImageAspectFlags::COLOR))
            .dst_subresource(layers(aspect))
            .extent(from.extent.into());
        let layout = self.read_layout(from);
        // SAFETY: `load`'s contract.
        unsafe {
            let on = &self.device.0.device;
            on.cmd_copy_image(commands, from.image, layout, to, WRITTEN, &[region]);
        }
    }

    /// Draw the plane into the image of another size.
    unsafe fn blit(&self, commands: vk::CommandBuffer, from: &Plane, to: &Resized) {
        let whole = |e: vk::Extent2D| {
            let end = vk::Offset3D {
                x: e.width as i32,
                y: e.height as i32,
                z: 1,
            };
            [vk::Offset3D::default(), end]
        };
        let region = vk::ImageBlit::default()
            .src_subresource(layers(vk::ImageAspectFlags::COLOR))
            .src_offsets(whole(from.extent))
            .dst_subresource(layers(vk::ImageAspectFlags::COLOR))
            .dst_offsets(whole(to.shape.extent));
        // SAFETY: `load`'s contract; every card filters this format.
        unsafe {
            let on = &self.device.0.device;
            on.cmd_blit_image(
                commands,
                from.image,
                vk::ImageLayout::GENERAL,
                to.image.image,
                WRITTEN,
                &[region],
                to.filter,
            );
        }
    }

    /// One barrier over `images`, each from its first layout to its second.
    unsafe fn turn_over(
        &self,
        commands: vk::CommandBuffer,
        images: &[(vk::Image, vk::ImageLayout, vk::ImageLayout)],
    ) {
        let barriers: Vec<_> = images
            .iter()
            .map(|&(image, from, to)| {
                vk::ImageMemoryBarrier::default()
                    .image(image)
                    .subresource_range(Plane::RANGE)
                    .old_layout(from)
                    .new_layout(to)
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(
                        vk::AccessFlags::TRANSFER_READ | vk::AccessFlags::TRANSFER_WRITE,
                    )
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            })
            .collect();
        let copies = vk::PipelineStageFlags::TRANSFER;
        // SAFETY: `load`'s contract.
        unsafe {
            self.device.0.device.cmd_pipeline_barrier(
                commands,
                copies,
                copies,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
        }
    }

    /// Wait on the CPU until the timeline has `value`; `false` = not within the time. `None` = as
    /// long as it takes: the work it belongs to waits for nothing of another program, so it ends or
    /// the device is lost.
    pub fn wait(&self, value: u64, within: Option<Duration>) -> Result<bool, EncodeError> {
        let (semaphores, values) = ([self.timeline], [value]);
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        let within = within.and_then(|w| u64::try_from(w.as_nanos()).ok());
        // SAFETY: a live timeline semaphore of this device.
        let waited = unsafe {
            let on = &self.device.0.device;
            on.wait_semaphores(&info, within.unwrap_or(u64::MAX))
        };
        match waited {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(e) => Err(EncodeError::of("vkWaitSemaphores")(e)),
        }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        // The images and the commands must not go while the card works with them. A lost device has
        // no work.
        if let Err(e) = self.wait(self.value, None) {
            tracing::warn!("{e} while the last copy was waited for");
        }
        // SAFETY: ours alone, and their work is over. The images go by their own drops.
        unsafe {
            let on = &self.device.0.device;
            on.destroy_command_pool(self.pool, None);
            on.destroy_semaphore(self.timeline, None);
        }
    }
}

const WRITTEN: vk::ImageLayout = vk::ImageLayout::TRANSFER_DST_OPTIMAL;

/// How the colour is drawn at the stream's size; `None` = it has it.
fn filter(way: Way) -> Option<vk::Filter> {
    match way {
        // at exactly half the height the filter's middle is between two rows: each new one is the
        // mean of two
        Way::HalveColour => Some(vk::Filter::LINEAR),
        // at exactly twice the width each sample is taken twice
        Way::DoubleColour => Some(vk::Filter::NEAREST),
        Way::AsItIs | Way::Convert => None,
    }
}

/// The colour's plane at the size the stream has.
fn resized(way: Way, colour: Shape) -> Shape {
    let mut extent = colour.extent;
    match way {
        Way::HalveColour => extent.height /= 2,
        Way::DoubleColour => extent.width *= 2,
        Way::AsItIs | Way::Convert => {}
    }
    Shape { extent, ..colour }
}

#[cfg(test)]
#[path = "load_tests.rs"]
mod tests;

fn layers(aspect: vk::ImageAspectFlags) -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers::default()
        .aspect_mask(aspect)
        .layer_count(1)
}

impl Between {
    fn new(device: &EncodeDevice, shape: Shape) -> Result<Self, EncodeError> {
        let usage = vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED;
        let image = OwnImage::new(device, shape.format, shape.extent, usage)?;
        let theirs = pfvk::Image::from_raw(image.image.as_raw());
        let layout = pfvk::ImageLayout::GENERAL;
        let source = SourceImage::new(&device.0.context, theirs, Handoff::Device { layout })
            .map_err(EncodeError::library)?;
        let source = Some(source);
        Ok(Self { source, image })
    }
}
