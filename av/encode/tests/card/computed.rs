//! Pictures that a shader draws with `card_compute`, on a queue family that only computes, encoded
//! as they lie there (vstack#194).

use std::sync::Arc;

use card_compute::ash::vk;
use card_compute::{
    point, Bound, Card, Choice, Features, Found, Image, Job, Kit, Pass, Wants, DRAWN,
};
use card_encode::vulkan::{EncodeDevice, OwnPicture, Requirements};
use card_encode::Settings;
use card_share::vulkan::Plane;

use crate::gpu::LIMIT;
use crate::shader::shader;
use crate::{bytes, compare, new, scene, take, SMALL};

/// The scene, as `scene.rs` draws it on the CPU.
const SCENE: &str = "
struct Settings { size: vec2<u32>, left: u32 }
var<immediate> s: Settings;
@group(0) @binding(0) var brightness: texture_storage_2d<r8unorm, write>;
@group(0) @binding(1) var colour: texture_storage_2d<rg8unorm, write>;

fn pixel(at: vec2<u32>) -> vec3<f32> {
    let p = vec2<f32>(at) / vec2<f32>(s.size);
    var c = vec3(0.2 + 0.5 * p.x, 0.25 + 0.4 * p.y, 0.7 - 0.4 * p.x * p.y);
    let across = at.x >= s.left && at.x < s.left + s.size.x / 4u;
    if across && at.y >= s.size.y / 3u && at.y < s.size.y * 2u / 3u {
        c = vec3(0.9 - 0.3 * p.y, 0.35 + 0.3 * p.x, 0.2);
    }
    let y = dot(c, vec3(0.2126, 0.7152, 0.0722));
    let ycbcr = vec3(219.0 * y, 224.0 * (c.b - y) / 1.8556, 224.0 * (c.r - y) / 1.5748);
    return (ycbcr + vec3(16.0, 128.0, 128.0)) / 255.0;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= s.size / 2u) { return; }
    let first = id.xy * 2u;
    var sum = vec2(0.0);
    for (var n = 0u; n < 4u; n++) {
        let at = first + vec2(n % 2u, n / 2u);
        let c = pixel(at);
        textureStore(brightness, at, vec4(c.x));
        sum += c.yz;
    }
    textureStore(colour, id.xy, vec4(sum / 4.0, 0.0, 0.0));
}";

/// The second lane: the first one is for more important work.
const LANE: usize = 1;

/// A card for two lanes that only compute, with everything that the encoder asks for.
fn open() -> (Arc<Card>, u32) {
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
    let s: Settings = SMALL;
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
    let device = device.expect("the program's device");
    let (mut encoder, mut packets) = new(&device, s);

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
