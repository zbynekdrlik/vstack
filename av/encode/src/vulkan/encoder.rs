//! A stream's encoder.

use std::time::Duration;

use card_share::vulkan::ash::vk::{self, Handle};
use card_share::vulkan::{CardPictures, Plane};
use card_share::{Picture, ShareReader};
use pfash::vk as pfvk;
use pfash::vk::Handle as _;
use pixelforge::{BitDepth, EncodeFuture, Encoder, Frame, TimelinePoint};

use super::load::{Input, Loader, Target};
use super::map::fits;
use super::packets::{packets, Hand};
use super::{EncodeDevice, EncodeError, Packets};
use crate::settings::Way;
use crate::{Profile, Settings};

/// A picture in images of the program's own.
#[derive(Debug, Clone, Copy)]
pub struct OwnPicture<'a> {
    /// As `card_share::vulkan` has them for the format: Y and CbCr, or RGBA.
    pub planes: &'a [Plane],
    /// The point of a timeline semaphore after which the picture is drawn; `None` = it is already.
    pub after: Option<(vk::Semaphore, u64)>,
}

/// A picture on its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Submitted {
    /// Its number in the stream, from 1, as its packet has it.
    pub number: u64,
    /// The value [`CardEncoder::timeline`] has when the program's images have been read. They can
    /// be drawn over then.
    pub read: u64,
}

/// Writes one stream.
pub struct CardEncoder {
    /// Before `load`: its drop waits for the encodes, which read what `load` copied.
    library: Encoder,
    /// After `library`, whose semaphores it destroys.
    _leftovers: Leftovers,
    load: Loader,
    hand: Hand<EncodeFuture>,
    device: EncodeDevice,
    settings: Settings,
}

/// The library keeps the semaphores of an encoder that is gone until its context goes, and with
/// NVIDIA's driver each is an open file. Dropped after the encoder, this lets go of them.
struct Leftovers(EncodeDevice);

impl Drop for Leftovers {
    fn drop(&mut self) {
        // SAFETY: this crate hands out no point of the library's, and each encoder of the device
        // took its own images' points back before its library went.
        unsafe { self.0 .0.context.destroy_retired_semaphores() };
    }
}

impl Drop for CardEncoder {
    fn drop(&mut self) {
        self.load.forget_encoder();
    }
}

impl std::fmt::Debug for CardEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CardEncoder({:?})", self.settings)
    }
}

impl CardEncoder {
    /// An encoder and the packets it will write.
    pub fn new(device: &EncodeDevice, settings: Settings) -> Result<(Self, Packets), EncodeError> {
        settings.check()?;
        let codec = settings.profile.codec().library();
        let context = &device.0.context;
        let baseline = settings.profile == Profile::H264ConstrainedBaseline;
        let chroma = settings.chroma();
        let levels = context.encode_quality_levels(codec, chroma, BitDepth::Eight, baseline);
        if levels == 0 {
            let why = format!("it does not write {:?}", settings.profile);
            return Err(EncodeError::Unsupported(why));
        }
        let leftovers = Leftovers(device.clone());
        // Made at its highest rate, which it can never leave upwards, and then set to its own.
        let maps = device.has_maps()
            && settings.wants_maps()
            && context
                .quantization_map_support(chroma, BitDepth::Eight, baseline)
                .is_some_and(|card| fits(&card, settings.width, settings.height));
        let config = settings.config(levels)?.with_quantization_map(maps);
        let mut library = Encoder::new(context.clone(), config).map_err(EncodeError::library)?;
        library
            .set_rate_control(settings.rate_control(settings.rate))
            .map_err(EncodeError::library)?;
        let map = match maps {
            true => library
                .input_slot()
                .map_err(EncodeError::library)?
                .quantization_map(),
            false => None,
        };
        let map = map.map(|map| vk::Extent2D {
            width: map.extent.width,
            height: map.extent.height,
        });
        let load = Loader::new(device, &settings, map)?;
        tracing::info!(?settings, maps, "an encoder on the card");
        let (hand, packets) = packets();
        let encoder = Self {
            library,
            _leftovers: leftovers,
            load,
            hand,
            device: device.clone(),
            settings,
        };
        Ok((encoder, packets))
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Whether each picture comes with a map, see the module's documentation.
    pub fn has_maps(&self) -> bool {
        self.load.has_maps()
    }

    /// Bits a second from the next picture on, at most [`Settings::highest_rate`]. No key picture
    /// comes with it.
    pub fn set_rate(&mut self, rate: u32) -> Result<(), EncodeError> {
        self.settings.check_rate(rate)?;
        self.library
            .set_rate_control(self.settings.rate_control(rate))
            .map_err(EncodeError::library)?;
        self.settings.rate = rate;
        Ok(())
    }

    /// Encode another program's picture, one that
    /// [`CardPictures::newest_finished`] gave; as a key picture when `key` says so. Gives its number
    /// in the stream, or `None` when the writer came round before the picture was read: then nothing
    /// was encoded and the next picture is the one to take, with the same `key`.
    ///
    /// It waits on the CPU for the copy, and when two pictures are still being encoded for the
    /// older one.
    ///
    /// # Safety
    /// `pictures` were opened on the Vulkan device of this encoder, and this call is the only one
    /// that acquires `picture` from them: the program records no acquire of its own, and hands the
    /// picture over once, to one encoder. For a second stream it keeps a copy and uses
    /// [`CardEncoder::encode`].
    pub unsafe fn encode_shared(
        &mut self,
        pictures: &CardPictures,
        share: &ShareReader,
        picture: &Picture,
        key: bool,
    ) -> Result<Option<u64>, EncodeError> {
        self.hand.check()?;
        let (spec, s) = (share.spec(), &self.settings);
        if (spec.format, spec.width, spec.height) != (s.input, s.width, s.height) {
            return Err(EncodeError::other_picture(spec, s));
        }
        let planes = pictures.planes(picture);
        self.load.check(&planes)?;
        let family = self.device.0.family;
        let from = Input {
            planes: &planes,
            after: None,
        };
        let target = self.target()?;
        let read = vk::AccessFlags::TRANSFER_READ;
        let copies = vk::PipelineStageFlags::TRANSFER;
        // SAFETY: the planes are the share's, in GENERAL once acquired; the acquire is recorded for
        // the family of the copy queue.
        let value = unsafe {
            self.load.load(from, target, |commands| {
                pictures.record_acquire(commands, picture, family, copies, read)
            })?
        };
        self.load.wait(value, None)?;
        if !share.still_valid(picture) {
            return Ok(None);
        }
        self.submit(value, picture.grid_ns, key).map(Some)
    }

    /// Encode a picture of the program's own, with its time; as a key picture when `key` says so.
    ///
    /// It waits on the CPU when two pictures are still being encoded, for the older one, and with an
    /// RGBA picture until the one before it is drawn and converted.
    ///
    /// # Safety
    /// - The images are of this encoder's Vulkan device, in `GENERAL`, with the usage
    ///   `TRANSFER_SRC`, and stay as they are until [`Submitted::read`]. After an error they are
    ///   free at once.
    /// - They are the copy queue's to read: made with `CONCURRENT` sharing that names its family, or
    ///   last used on a queue of that family.
    /// - The work that signals [`OwnPicture::after`] is submitted already, or another thread does it
    ///   whatever this one waits for: until then every encoder of the device may wait, also while it
    ///   is made or dropped.
    pub unsafe fn encode(
        &mut self,
        picture: OwnPicture<'_>,
        grid_ns: i64,
        key: bool,
    ) -> Result<Submitted, EncodeError> {
        self.hand.check()?;
        self.load.check(picture.planes)?;
        let OwnPicture { planes, after } = picture;
        let target = self.target()?;
        let device = &self.device.0.device;
        // SAFETY: the caller's contract; the barrier is recorded outside a render pass.
        let read = unsafe {
            self.load
                .load(Input { planes, after }, target, |commands| {
                    // what the program wrote, on this queue or before the semaphore
                    let written = [vk::MemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)];
                    device.cmd_pipeline_barrier(
                        commands,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &written,
                        &[],
                        &[],
                    );
                })?
        };
        match self.submit(read, grid_ns, key) {
            Ok(number) => Ok(Submitted { number, read }),
            Err(e) => {
                // the caller learns no `read` to wait for
                self.load.wait(read, None)?;
                Err(e)
            }
        }
    }

    /// Goes up with each picture handed over, see [`Submitted::read`]. It lives as long as this
    /// encoder.
    pub fn timeline(&self) -> vk::Semaphore {
        self.load.timeline
    }

    /// Wait on the CPU until the images of the picture with this [`Submitted::read`] have been
    /// read; `false` = not within the time.
    pub fn wait_read(&self, read: u64, within: Duration) -> Result<bool, EncodeError> {
        self.load.wait(read, Some(within))
    }

    /// Where the next picture goes; waits until the library has a free image.
    fn target(&self) -> Result<Target, EncodeError> {
        if self.settings.way()? == Way::Convert {
            return Ok(Target::Between);
        }
        let slot = self.library.input_slot().map_err(EncodeError::library)?;
        let image = |theirs: pfvk::Image| vk::Image::from_raw(theirs.as_raw());
        Ok(Target::Encoder {
            image: image(slot.image()),
            map: slot.quantization_map().map(|map| image(map.image)),
        })
    }

    /// Hand the picture loaded last to the library, to encode once the timeline has `loaded`.
    fn submit(&mut self, loaded: u64, grid_ns: i64, key: bool) -> Result<u64, EncodeError> {
        if key {
            self.library.request_idr();
        }
        let timeline = pfvk::Semaphore::from_raw(self.load.timeline.as_raw());
        let after = [TimelinePoint::new(timeline, loaded)];
        let frame = match self.load.between() {
            Some(source) => Frame::image(source),
            None => Frame::input(self.library.input_slot().map_err(EncodeError::library)?),
        };
        let packet = self
            .library
            .submit(frame.wait(&after))
            .map_err(EncodeError::library)?;
        self.hand.hand(grid_ns, packet)
    }
}
