//! Pictures that a shader draws with `card_compute`, on a queue family that only computes, encoded
//! as they lie there (vstack#194). This is how a program with `card_compute` turns on a broadcast's
//! maps.

use std::sync::Arc;

use card_compute::ash::vk;
use card_compute::{
    point, Bound, Card, Choice, Features, Found, Image, Job, Kit, Pass, Wants, DRAWN,
};
use card_encode::vulkan::{EncodeDevice, MapFeature, OwnPicture, Requirements};
use card_encode::{Settings, Use};
use card_share::vulkan::Plane;

use crate::gpu::LIMIT;
use crate::shader::shader;
use crate::{bytes, compare, new, scene, take, SMALL};

/// The scene, as `scene.rs` draws it on the CPU.
const SCENE: &str = include_str!("scene.wgsl");

/// The second lane: the first one is for more important work.
const LANE: usize = 1;

/// A card for two lanes that only compute, with everything that the encoder asks for, and what it can
/// have more.
fn open() -> (Arc<Card>, u32) {
    let mut copies = 0;
    let wants = |found: &Found| {
        // SAFETY: the card belongs to the instance.
        let needs = unsafe { Requirements::of(found.instance, found.physical) }.ok()?;
        let family = found.family(vk::QueueFlags::COMPUTE, vk::QueueFlags::GRAPHICS)?;
        if needs.map_extensions.is_empty() {
            return None;
        }
        copies = needs.copy_family;
        let full = vk::PhysicalDeviceYcbcr2Plane444FormatsFeaturesEXT::default();
        Some(Wants {
            others: vec![(needs.encode_family, 1), (needs.copy_family, 1)],
            extensions: [needs.extensions, needs.map_extensions].concat(),
            features: Features {
                vulkan11: vk::PhysicalDeviceVulkan11Features::default()
                    .sampler_ycbcr_conversion(true),
                more: vec![
                    Box::new(full.ycbcr2plane444_formats(true)),
                    Box::new(MapFeature::default()),
                ],
                ..Features::default()
            },
            ..Wants::lanes(family, [1.0, 0.5])
        })
    };
    // SAFETY: the extensions and features are those that `Requirements` names, each once.
    let card = unsafe { Card::open(c"card-encode's tests", &Choice::Best, wants) };
    (
        Arc::new(card.expect("a card that computes and encodes")),
        copies,
    )
}

#[test]
fn what_a_shader_draws_is_encoded_where_it_lies() {
    let s = Settings {
        purpose: Use::Broadcast,
        ..SMALL
    };
    let (card, copies) = open();
    let mut kit = Kit::new(&card);
    let mut image = |format, width, height| {
        let extent = vk::Extent2D { width, height };
        let read = vk::ImageUsageFlags::TRANSFER_SRC;
        let image = kit.image(format, extent, read, &[copies]);
        image.expect("an image")
    };
    let pictures: [[Image; 2]; 3] = std::array::from_fn(|_| {
        [
            image(vk::Format::R8_UNORM, s.width, s.height),
            image(vk::Format::R8G8_UNORM, s.width / 2, s.height / 2),
        ]
    });
    let places = pictures.map(|planes| planes.map(Bound::from));
    // SAFETY: the shader is naga's, and has these two bindings and 12 bytes of settings, which naga
    // rounds up to 16.
    let pass = unsafe { Pass::new(&mut kit, &shader(SCENE), 16, &places) }.expect("the pass");
    let commands = kit.command_buffers(pictures.len()).expect("commands");

    // SAFETY: the card was opened with what `Requirements` says, its queue 0 of both families is
    // the encoder's alone, and it outlives the encoder.
    let device = unsafe { EncodeDevice::new(card.instance(), card.physical(), card.device(), 0) };
    // SAFETY: the card was opened with what maps need, or it has none of it and is not chosen.
    let device = unsafe { device.expect("the program's device").with_maps() };
    let (mut encoder, mut packets) = new(&device, s);
    assert!(encoder.has_maps());

    // Of each place: when it was drawn, and when the encoder had read it.
    let mut last = [(0, 0); 3];
    let mut written = Vec::new();
    for n in 0..scene::LENGTH {
        let turn = n as usize % pictures.len();
        let (drawn, read) = last[turn];
        card.wait_for(LANE, drawn, LIMIT).expect("the card draws");
        let left = n as u32 * s.width / 32;
        let settings = [s.width, s.height, left, 0].map(u32::to_ne_bytes);
        let groups = [s.width / 2, s.height / 2].map(|side| side.div_ceil(8));
        // SAFETY: the commands of this place are done. The images are drawn over only when the
        // encoder has read them, which the card waits for, and everything is of this card and
        // outlives the work.
        let drawn = unsafe {
            let job = Job::begin(&card, commands[turn], None).expect("a job");
            job.renew(&pictures[turn], card_compute::DRAWING);
            pass.record(&job, turn, settings.as_flattened(), groups);
            // The encoder's queue waits for the semaphore, and that takes over what was drawn.
            job.barrier(DRAWN, card_compute::USING);
            job.submit(LANE, &[point(encoder.timeline(), read)], &[])
        };
        let drawn = drawn.expect("the card takes it");
        let planes = pictures[turn].map(|image| Plane {
            image: image.image,
            format: image.format,
            extent: image.extent,
        });
        let picture = OwnPicture {
            planes: &planes,
            after: Some((card.timeline(LANE), drawn)),
        };
        // SAFETY: images of this device in GENERAL, shared with the copy queue's family, drawn over
        // only after they were read; the drawing is submitted.
        let done = unsafe { encoder.encode(picture, n as i64, false) }.expect("encode");
        last[turn] = (drawn, done.read);
        if n >= 2 {
            written.push(take(&mut packets));
        }
    }
    written.extend([take(&mut packets), take(&mut packets)]);
    assert!(encoder.wait_read(last[2].1, LIMIT).expect("the card"));

    let which: Vec<_> = (0..scene::LENGTH).collect();
    let [y, cb, cr] = compare(&s, &bytes(&written), &which);
    println!("drawn by a shader: Y {y:.1} Cb {cb:.1} Cr {cr:.1} dB at worst");
    assert!(y > 40.0 && cb > 40.0 && cr > 40.0);
}
