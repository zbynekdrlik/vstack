//! Whoever takes the picture from the share: on a device of its own, as another program.

use std::sync::Arc;
use std::time::Duration;

use card_compute::ash::vk;
use card_compute::{Card, Choice, Found, Job, Kit, Mapped, Wants, READING, UPLOADED};
use card_share::vulkan::{CardDevice, CardPictures, REQUIRED_EXTENSIONS};
use card_share::{ShareName, ShareReader};

pub const LIMIT: Duration = Duration::from_secs(20);

pub struct Seen {
    pub due_ns: i64,
    /// The brightness, and the colour.
    pub planes: [Vec<u8>; 2],
}

pub struct Screen {
    pub share: ShareReader,
    pictures: CardPictures,
    /// The number of the last picture that was looked at.
    last: u64,
    commands: vk::CommandBuffer,
    buffer: vk::Buffer,
    bytes: Mapped,
    _kit: Kit,
    card: Arc<Card>,
}

impl Screen {
    pub fn new(name: &ShareName) -> Self {
        let wants = |found: &Found| {
            let family = found.family(vk::QueueFlags::COMPUTE, vk::QueueFlags::empty())?;
            Some(Wants {
                extensions: REQUIRED_EXTENSIONS.to_vec(),
                ..Wants::lanes(family, [1.0])
            })
        };
        // SAFETY: what these extensions need is in Vulkan 1.1.
        let card = unsafe { Card::open(c"card-decode's tests", &Choice::Best, wants) };
        let card = Arc::new(card.expect("a card"));
        // SAFETY: made with those extensions; the pictures go before the card, and every job on
        // them is waited for.
        let device = unsafe { CardDevice::new(card.instance(), card.physical(), card.device()) };
        let mut share = ShareReader::connect(name).expect("connect");
        let pictures = CardPictures::open(&device.expect("the device"), &mut share);
        let spec = share.spec();
        let len = (spec.width * spec.height * 3 / 2) as usize;
        let mut kit = Kit::new(&card);
        let (buffer, bytes) = kit
            .system_buffer(len, vk::BufferUsageFlags::TRANSFER_DST)
            .expect("a buffer");
        Self {
            pictures: pictures.expect("the pictures"),
            share,
            last: 0,
            commands: kit.command_buffers(1).expect("commands")[0],
            buffer,
            bytes,
            _kit: kit,
            card,
        }
    }

    /// The pictures that came since the last call, in their order. So many as the share has slots
    /// less one are sure to be there.
    pub fn new_ones(&mut self) -> Vec<Seen> {
        let mut seen = Vec::new();
        while self.share.offered() > self.last {
            let picture = self.pictures.after_finished(&self.share, self.last, LIMIT);
            let picture = picture.expect("look").expect("a finished picture");
            assert_eq!(picture.number, self.last + 1, "one is lost");
            self.last = picture.number;
            let planes = self.pictures.planes(&picture);
            let family = self.card.family();
            // SAFETY: the picture is acquired once, and the card is done with it before this ends.
            // The buffer is as long as the planes together.
            unsafe {
                let job = Job::begin(&self.card, self.commands, None).expect("a job");
                let (stage, access) = (
                    vk::PipelineStageFlags::TRANSFER,
                    vk::AccessFlags::TRANSFER_READ,
                );
                self.pictures
                    .record_acquire(self.commands, &picture, family, stage, access);
                let mut at = 0;
                for plane in &planes {
                    let layers = vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1);
                    let region = vk::BufferImageCopy::default()
                        .buffer_offset(at)
                        .image_subresource(layers)
                        .image_extent(plane.extent.into());
                    at += u64::from(plane.extent.width) * u64::from(plane.extent.height);
                    self.card.device().cmd_copy_image_to_buffer(
                        self.commands,
                        plane.image,
                        vk::ImageLayout::GENERAL,
                        self.buffer,
                        &[region],
                    );
                }
                job.barrier(UPLOADED, READING);
                let number = job.submit(0, &[], &[]).expect("the card takes it");
                self.card.wait_for(0, number, LIMIT).expect("the card");
            }
            assert!(self.share.still_valid(&picture));
            // SAFETY: the card is done with it.
            let all = unsafe { self.bytes.bytes() };
            let (luma, colour) = all.split_at(all.len() / 3 * 2);
            seen.push(Seen {
                due_ns: picture.grid_ns,
                planes: [luma.to_vec(), colour.to_vec()],
            });
        }
        seen
    }

    /// The one picture that came since the last call.
    pub fn new_one(&mut self) -> Seen {
        let mut all = self.new_ones();
        assert_eq!(all.len(), 1, "pictures");
        all.pop().expect("one")
    }
}
