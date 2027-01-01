//! The card, the library that decodes, and the share.

use std::ffi::CStr;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use card_compute::ash::vk::{self, Handle};
use card_compute::{point, Card, Choice, Found, InUse, Job, Kit, Wants};
use card_compute::{DOWNLOADING, DRAWING, DRAWN, UPLOADED};
use card_share::vulkan::{CardDevice, CardWriter, REQUIRED_EXTENSIONS};
use card_share::{PixelFormat, ShareName, ShareSpec};
use pfash::vk::Handle as _;
use pixelforge::decoder::{DecodeConfig, DecodeStatus, DecodedFrame, Decoder, FramePoll};
use pixelforge::encoder::{BitDepth, ChromaFormat};
use pixelforge::vulkan::{DeviceQueue, VideoContextBuilder};
use pixelforge::Codec;

use crate::outcome::{Decoded, Fed, Watch};
use crate::scale::Scaler;
use crate::{DecodeError, Outcome};

/// So long the card may need to draw a picture until it counts as hanging.
const PATIENCE: Duration = Duration::from_secs(2);
/// What a picture that is not to be shown carries in place of its time.
const HIDDEN: i64 = i64::MIN;
/// The only lane.
const LANE: usize = 0;

/// Decodes a stream of H.264 on a card of its own opening and draws it into a share.
///
/// It can move to another thread. Dropping it ends the share; when the card hangs while it draws, a
/// thread stays behind to clean up.
pub struct CardDecoder {
    /// There until it is dropped.
    parts: Option<Parts>,
    watch: Watch,
    /// What [`CardDecoder::decode`] gave as an error is the end.
    ended: bool,
    card: Arc<Card>,
}

/// What the card may be using. In the order in which it goes.
struct Parts {
    /// The picture that the card is drawing from.
    shown: Option<DecodedFrame>,
    library: Decoder,
    /// For the size of the last picture.
    scaler: Option<Scaler>,
    writer: CardWriter,
    size: vk::Extent2D,
    commands: vk::CommandBuffer,
    /// The commands are its.
    kit: Kit,
}

impl fmt::Debug for CardDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CardDecoder({:?}, {:?})", self.card, self.watch)
    }
}

impl CardDecoder {
    /// Opens the card for the application with this name and offers the share, for readers of the
    /// group `gid` too, as [`CardWriter::bind`] does. The picture fills the whole share, whatever
    /// its shape is. `spec` has to be [`PixelFormat::Yuv420`].
    ///
    /// The first picture comes with the first key picture; until then the share has none.
    pub fn open(
        application: &CStr,
        choice: &Choice,
        name: &ShareName,
        spec: &ShareSpec,
        gid: Option<u32>,
    ) -> Result<Self, DecodeError> {
        if spec.format != PixelFormat::Yuv420 {
            return Err(DecodeError::Unsupported("only a share of 4:2:0 pictures"));
        }
        let mut of_decoding = 0;
        // SAFETY: the extensions are those that `card-share` and the library name together, and the
        // features they need are always turned on by `card-compute`.
        let card = unsafe {
            Card::open(application, choice, |found| {
                let (wants, family) = wants(found)
                    .inspect_err(|why| tracing::warn!("{} is left out: {why}", found.name))
                    .ok()?;
                of_decoding = family;
                Some(wants)
            })?
        };
        let card = Arc::new(card);
        let library = library(&card, of_decoding)?;
        // SAFETY: the device was made for Vulkan 1.3 with these extensions and the timeline
        // semaphore. `Parts` go before the card, and only when it is done with them.
        let device = unsafe { CardDevice::new(card.instance(), card.physical(), card.device())? };
        let writer = CardWriter::bind(&device, name, spec, gid)?;
        let mut kit = Kit::new(&card);
        let commands = kit.command_buffers(1)?[0];
        let finds_spoiled = library.tells_complete();
        tracing::info!(
            card = card.name(),
            share = name.as_str(),
            finds_spoiled,
            "ready to decode"
        );
        Ok(Self {
            parts: Some(Parts {
                shown: None,
                library,
                scaler: None,
                writer,
                size: vk::Extent2D {
                    width: spec.width,
                    height: spec.height,
                },
                commands,
                kit,
            }),
            watch: Watch::default(),
            ended: false,
            card,
        })
    }

    /// Decodes one access unit in Annex B (start codes before each NAL unit) and draws its picture
    /// for `due_ns`, the time that a reader of the share finds with it
    /// ([`card_share::Picture::grid_ns`]). With `None` the picture is only decoded, for those after
    /// it.
    ///
    /// The answer is about exactly this unit. When this returns, its picture is drawn and offered, a
    /// damaged one too, if the stream says that it has no B pictures ("Without delay" in the
    /// [documentation of the crate](crate)). In another stream it can come out with a later unit, in
    /// the order of showing and with its own time.
    ///
    /// An error is the end: the card is lost or refuses work. Make a new one then. Whatever is wrong
    /// with the stream is an [`Outcome`].
    ///
    /// It waits for the card's decoder for as long as the driver lets it work. A program that has to
    /// go on when that hangs decodes in a process of its own and ends it. A thread would keep the name
    /// of the share.
    pub fn decode(&mut self, unit: &[u8], due_ns: Option<i64>) -> Result<Outcome, DecodeError> {
        let parts = self.parts.as_mut().filter(|_| !self.ended);
        let parts = parts.ok_or(DecodeError::Ended)?;
        // Also when this panics: the card may still be using the commands.
        self.ended = true;
        let outcome = parts.decode(&self.card, &mut self.watch, unit, due_ns)?;
        self.ended = false;
        Ok(outcome)
    }

    /// How many are connected to the share.
    pub fn readers(&self) -> usize {
        self.parts
            .as_ref()
            .map_or(0, |parts| parts.writer.readers())
    }

    /// Whether this card says of a picture that its data was spoiled ([`Damage::Broken`]). NVIDIA's
    /// do. AMD's driver says nothing (Mesa 26, and its `main` of 1.1.2027), so there such a picture is
    /// shown and counts as whole. What is missing is found on every card.
    ///
    /// [`Damage::Broken`]: crate::Damage::Broken
    pub fn finds_spoiled(&self) -> bool {
        self.parts
            .as_ref()
            .is_some_and(|parts| parts.library.tells_complete())
    }

    /// The name of the card.
    pub fn card(&self) -> &str {
        self.card.name()
    }
}

impl Drop for CardDecoder {
    fn drop(&mut self) {
        if let Some(parts) = self.parts.take() {
            InUse::new(&self.card, LANE, parts).let_go(PATIENCE);
        }
    }
}

impl Parts {
    fn decode(
        &mut self,
        card: &Card,
        watch: &mut Watch,
        unit: &[u8],
        due_ns: Option<i64>,
    ) -> Result<Outcome, DecodeError> {
        // The library gives the picture back with the number that came with its unit.
        let carried = due_ns.unwrap_or(HIDDEN) as u64;
        let mut fed = match self.library.decode(unit, carried) {
            // The library takes such bytes without a word.
            _ if !unit.is_empty() && !has_start_code(unit) => {
                Fed::Unreadable("it has no start code, so it is not in Annex B".into())
            }
            Ok(DecodeStatus::NeedsKeyframe) => Fed::NeedsKey,
            Ok(_) => Fed::Taken,
            Err(e) => Fed::Unreadable(DecodeError::unless_of_the_stream(e)?),
        };
        let reports = self.library.settle();
        while let FramePoll::Frame(frame) = self.library.try_next_frame()? {
            let due_ns = frame.pts() as i64;
            if let Some(why) = cannot_show(&frame) {
                fed = Fed::Unreadable(why);
            } else if due_ns != HIDDEN {
                self.show(card, frame, due_ns)?;
            }
        }
        let pictures: Vec<_> = reports
            .iter()
            .map(|report| Decoded {
                key: report.is_keyframe,
                missing: report.missing,
                broken: report.complete == Some(false),
            })
            .collect();
        Ok(watch.judge(fed, &pictures))
    }

    /// Draws the picture into the share, waits for it and offers it.
    fn show(&mut self, card: &Card, frame: DecodedFrame, due_ns: i64) -> Result<(), DecodeError> {
        let size = vk::Extent2D {
            width: frame.width(),
            height: frame.height(),
        };
        let scaler = match self.scaler.take().filter(|scaler| scaler.is_for(size)) {
            Some(scaler) => scaler,
            None => {
                tracing::info!(from = ?size, to = ?self.size, "a picture of a new size");
                Scaler::new(self.kit.card(), size, self.size)?
            }
        };
        let scaler = self.scaler.insert(scaler);
        let frame = self.shown.insert(frame);
        let drawing = self.writer.begin();
        // SAFETY: everything is of this card. The commands are those of the last picture, which the
        // card has finished, or `decode` would not go on. What they use stays in `self` until this
        // one is finished too, and when that fails, until `InUse` has seen it.
        let number = unsafe {
            let job = Job::begin(card, self.commands, None)?;
            take(&job, frame, scaler);
            job.barrier(UPLOADED, DRAWING);
            job.renew(&scaler.new, DRAWN);
            scaler.record(&job);
            job.barrier(DRAWN, DOWNLOADING);
            self.writer.record_begin(self.commands, &drawing);
            for (image, plane) in scaler.new.iter().zip(drawing.planes()) {
                let whole = region(vk::ImageAspectFlags::COLOR, 0, image.extent);
                card.device().cmd_copy_image(
                    self.commands,
                    image.image,
                    vk::ImageLayout::GENERAL,
                    plane.image,
                    vk::ImageLayout::GENERAL,
                    &[whole],
                );
            }
            (self.writer).record_end(self.commands, &drawing, card.family());
            let drawn = point(self.writer.timeline(), drawing.signal());
            job.submit(LANE, &[], &[drawn])?
        };
        card.wait_for(LANE, number, PATIENCE)?;
        self.shown = None;
        self.writer.commit(drawing, due_ns)?;
        Ok(())
    }
}

/// What this crate needs of a card, and the family that decodes. With the reason when it lacks it.
fn wants(found: &Found) -> Result<(Wants, u32), String> {
    let raw = (found.instance.handle(), found.physical);
    // SAFETY: `card-compute` has loaded the system's Vulkan loader, and these are of it.
    let (entry, instance, physical) = unsafe { theirs(raw.0, raw.1) }.map_err(|e| e.to_string())?;
    let needs = VideoContextBuilder::new()
        .require_decode(Codec::H264)
        .device_requirements(&entry, &instance, physical)
        .map_err(|e| e.to_string())?;
    let of_decoding = needs.queues.decode.ok_or("no queue family decodes")?;
    // The library and the lane copy and draw in one family, so that no image goes from one to
    // another. The first queue is the library's.
    let two = |without: vk::QueueFlags| {
        found.families.iter().position(|family| {
            family.queue_flags.contains(vk::QueueFlags::COMPUTE)
                && !family.queue_flags.intersects(without)
                && family.queue_count >= 2
        })
    };
    let family = two(vk::QueueFlags::GRAPHICS)
        .or_else(|| two(vk::QueueFlags::empty()))
        .ok_or("no queue family that computes has two queues")? as u32;
    let mut extensions = needs.extensions;
    extensions.extend(REQUIRED_EXTENSIONS);
    let wants = Wants {
        others: vec![(of_decoding, 1), (family, 1)],
        extensions,
        ..Wants::lanes(family, [1.0])
    };
    Ok((wants, of_decoding))
}

/// The library on the card that was opened with [`wants`].
fn library(card: &Arc<Card>, of_decoding: u32) -> Result<Decoder, DecodeError> {
    // SAFETY: as in `wants`.
    let (entry, instance, physical) = unsafe { theirs(card.instance().handle(), card.physical())? };
    // SAFETY: a live device of that instance.
    let device = unsafe {
        let device = pfash::vk::Device::from_raw(card.device().handle().as_raw());
        pfash::Device::load(instance.fp_v1_0(), device)
    };
    let copies = DeviceQueue::new(card.family(), 0);
    let context = VideoContextBuilder::new()
        .require_decode(Codec::H264)
        .with_decode_queue(DeviceQueue::new(of_decoding, 0))
        .with_transfer_queue(copies)
        .with_compute_queue(copies)
        .with_device_owner(Arc::clone(card))
        .build_from_existing(entry, instance, physical, device)?;
    Ok(Decoder::new(context, DecodeConfig::new(Codec::H264))?)
}

/// The same in the library's own ash.
///
/// # Safety
/// Live handles of the system's Vulkan loader.
unsafe fn theirs(
    instance: vk::Instance,
    physical: vk::PhysicalDevice,
) -> Result<(pfash::Entry, pfash::Instance, pfash::vk::PhysicalDevice), DecodeError> {
    // SAFETY: loading runs the start code of the system's Vulkan loader, which is made for that.
    let entry = unsafe { pfash::Entry::load() }
        .map_err(|e| DecodeError::Library(format!("Vulkan is not installed: {e}")))?;
    // SAFETY: the caller's contract.
    let instance = unsafe {
        let instance = pfash::vk::Instance::from_raw(instance.as_raw());
        pfash::Instance::load(entry.static_fn(), instance)
    };
    let physical = pfash::vk::PhysicalDevice::from_raw(physical.as_raw());
    Ok((entry, instance, physical))
}

fn has_start_code(unit: &[u8]) -> bool {
    unit.windows(3).any(|bytes| bytes == [0, 0, 1])
}

/// Why a decoded picture does not go into the share.
fn cannot_show(frame: &DecodedFrame) -> Option<String> {
    let (colour, depth) = (frame.chroma_format(), frame.bit_depth());
    let good = colour == ChromaFormat::Yuv420 && depth == BitDepth::Eight;
    (!good).then(|| format!("its pictures are {colour:?} with {depth:?} bits, not 4:2:0 with 8"))
}

/// The first commands: the visible part of the decoded picture comes into the scaler's images.
///
/// # Safety
/// The frame and the scaler are of the job's card and stay until it is done. Nobody else uses the
/// frame.
unsafe fn take(job: &Job, frame: &DecodedFrame, scaler: &Scaler) {
    let (device, commands) = (job.card().device(), job.commands());
    let image = vk::Image::from_raw(frame.image().as_raw());
    let layer = frame.array_layer();
    let planes = [vk::ImageAspectFlags::PLANE_0, vk::ImageAspectFlags::PLANE_1];
    let readable = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
    let barriers = [vk::ImageMemoryBarrier2::default()
        // The library's copy, which was waited for.
        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
        .dst_stage_mask(DOWNLOADING.0)
        .dst_access_mask(DOWNLOADING.1)
        .old_layout(vk::ImageLayout::from_raw(frame.layout().as_raw()))
        .new_layout(readable)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(planes[0] | planes[1])
                .level_count(1)
                .base_array_layer(layer)
                .layer_count(1),
        )];
    let info = vk::DependencyInfo::default().image_memory_barriers(&barriers);
    // SAFETY: the caller's contract. The frame is at least as large as its visible part, which the
    // scaler was made for, and its planes have the formats of the scaler's images.
    unsafe {
        device.cmd_pipeline_barrier2(commands, &info);
        job.renew(&scaler.decoded, UPLOADED);
        for (to, plane) in scaler.decoded.iter().zip(planes) {
            device.cmd_copy_image(
                commands,
                image,
                readable,
                to.image,
                vk::ImageLayout::GENERAL,
                &[region(plane, layer, to.extent)],
            );
        }
    }
}

/// So much from the corner of one image to the corner of another.
fn region(from: vk::ImageAspectFlags, layer: u32, extent: vk::Extent2D) -> vk::ImageCopy {
    let one = vk::ImageSubresourceLayers::default().layer_count(1);
    vk::ImageCopy::default()
        .src_subresource(one.aspect_mask(from).base_array_layer(layer))
        .dst_subresource(one.aspect_mask(vk::ImageAspectFlags::COLOR))
        .extent(extent.into())
}
