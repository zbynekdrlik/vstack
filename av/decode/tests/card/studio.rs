//! The scene of `card-encode`'s tests, drawn by a shader at any size and written as H.264 on the
//! card.

use std::sync::Arc;

use card_compute::ash::vk;
use card_compute::{Card, Choice, Features, Found, Image, Job, Kit, Pass, Wants};
use card_compute::{DRAWING, DRAWN, USING};
use card_encode::vulkan::{CardEncoder, EncodeDevice, OwnPicture, Packets, Requirements};
use card_encode::{FrameRate, PixelFormat, Profile, Settings, Use};
use card_share::vulkan::Plane;

use crate::screen::LIMIT;
use crate::shader::shader;

const SCENE: &str = include_str!("../../../encode/tests/card/scene.wgsl");

pub struct Studio {
    encoder: CardEncoder,
    packets: Packets,
    size: [u32; 2],
    /// The pictures so far.
    count: u64,
    images: [Image; 2],
    pass: Pass,
    commands: vk::CommandBuffer,
    _kit: Kit,
    card: Arc<Card>,
}

impl Studio {
    pub fn new(width: u32, height: u32, rate: u32) -> Self {
        let mut copies = 0;
        let wants = |found: &Found| {
            // SAFETY: the card belongs to the instance.
            let needs = unsafe { Requirements::of(found.instance, found.physical) }.ok()?;
            let family = found.family(vk::QueueFlags::COMPUTE, vk::QueueFlags::GRAPHICS)?;
            copies = needs.copy_family;
            let full = vk::PhysicalDeviceYcbcr2Plane444FormatsFeaturesEXT::default();
            Some(Wants {
                others: vec![(needs.encode_family, 1), (needs.copy_family, 1)],
                extensions: needs.extensions,
                features: Features {
                    vulkan11: vk::PhysicalDeviceVulkan11Features::default()
                        .sampler_ycbcr_conversion(true),
                    more: vec![Box::new(full.ycbcr2plane444_formats(true))],
                    ..Features::default()
                },
                ..Wants::lanes(family, [1.0])
            })
        };
        // SAFETY: the extensions and features are those that `Requirements` names, each once.
        let card = unsafe { Card::open(c"card-decode's tests", &Choice::Best, wants) };
        let card = Arc::new(card.expect("a card that computes and encodes"));
        let mut kit = Kit::new(&card);
        let mut image = |format, width, height| {
            let (extent, read) = (
                vk::Extent2D { width, height },
                vk::ImageUsageFlags::TRANSFER_SRC,
            );
            let image = kit.image(format, extent, read, &[copies]);
            image.expect("an image")
        };
        let images = [
            image(vk::Format::R8_UNORM, width, height),
            image(vk::Format::R8G8_UNORM, width / 2, height / 2),
        ];
        // SAFETY: the shader is naga's, and has these two bindings and 12 bytes of settings, which
        // naga rounds up to 16.
        let pass = unsafe { Pass::new(&mut kit, &shader(SCENE), 16, &[images]) };
        // SAFETY: the card was opened with what `Requirements` says, its queue 0 of both families
        // is the encoder's alone, and it outlives the encoder.
        let device =
            unsafe { EncodeDevice::new(card.instance(), card.physical(), card.device(), 0) };
        let settings = Settings {
            profile: Profile::H264High,
            input: PixelFormat::Yuv420,
            width,
            height,
            frame_rate: FrameRate {
                pictures: 30,
                seconds: 1,
            },
            rate,
            highest_rate: rate,
            purpose: Use::Live,
        };
        let (encoder, packets) =
            CardEncoder::new(&device.expect("the device"), settings).expect("the encoder");
        Self {
            encoder,
            packets,
            size: [width, height],
            count: 0,
            images,
            pass: pass.expect("the pass"),
            commands: kit.command_buffers(1).expect("commands")[0],
            _kit: kit,
            card,
        }
    }

    /// The next picture of the scene as a unit, the first is 0. With `key` it needs no other one.
    pub fn unit(&mut self, key: bool) -> Vec<u8> {
        let [width, height] = self.size;
        let left = (self.count % crate::scene::LENGTH) as u32 * width / 32;
        let settings = [width, height, left, 0].map(u32::to_ne_bytes);
        let groups = self.size.map(|side| (side / 2).div_ceil(8));
        // SAFETY: the last drawing and the encoder's reading of it are done, and everything is of
        // this card.
        unsafe {
            let job = Job::begin(&self.card, self.commands, None).expect("a job");
            job.renew(&self.images, DRAWING);
            (self.pass).record(&job, 0, settings.as_flattened(), groups);
            job.barrier(DRAWN, USING);
            let drawn = job.submit(0, &[], &[]).expect("the card takes it");
            self.card.wait_for(0, drawn, LIMIT).expect("the card");
        }
        let planes = self.images.map(|image| Plane {
            image: image.image,
            format: image.format,
            extent: image.extent,
        });
        let picture = OwnPicture {
            planes: &planes,
            after: None,
        };
        // SAFETY: images of this device in GENERAL, shared with the copy queue's family and drawn.
        let done = unsafe { self.encoder.encode(picture, 0, key) }.expect("encode");
        assert!(self.encoder.wait_read(done.read, LIMIT).expect("the card"));
        self.count += 1;
        let packet = self.packets.next_packet(LIMIT).expect("a packet");
        packet.expect("in time").data
    }
}
