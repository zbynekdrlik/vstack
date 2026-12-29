use std::sync::Arc;

use card_compute::ash::vk;
use card_compute::{Bound, Card, Error, Image, Kit, Pass};
use card_compute::{DOWNLOADING, DRAWING, DRAWN, READING, UPLOADED};

use crate::common::{card, run};
use crate::shader::shader;

const STORAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::STORAGE_BUFFER;
const TO: vk::BufferUsageFlags = vk::BufferUsageFlags::TRANSFER_DST;

/// Adds a number to each of its own.
const ADD: &str = "
var<immediate> more: vec2<u32>;
@group(0) @binding(0) var<storage, read> source: array<u32>;
@group(0) @binding(1) var<storage, read_write> sum: array<u32>;
@compute @workgroup_size(4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    sum[id.x] = source[id.x] + more.x + more.y;
}";

/// A picture of two planes, as `card_share` has them: brightness, and colour with half the columns.
const DRAW: &str = "
@group(0) @binding(0) var<storage, read> levels: array<u32>;
@group(0) @binding(1) var brightness: texture_storage_2d<r8unorm, write>;
@group(0) @binding(2) var colour: texture_storage_2d<rg8unorm, write>;
@compute @workgroup_size(4, 4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let level = f32(levels[id.x] + id.y);
    textureStore(brightness, id.xy, vec4(level / 255.0));
    let half = vec2(id.x / 2u, id.y);
    textureStore(colour, half, vec4(f32(id.x / 2u) / 255.0, f32(id.y + 100u) / 255.0, 0.0, 0.0));
}";

fn numbers(numbers: &[u32]) -> Vec<u8> {
    numbers.iter().flat_map(|n| n.to_ne_bytes()).collect()
}

#[test]
fn a_shader_works_on_the_buffers_of_its_place() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let mut buffer = || kit.system_buffer(16, STORAGE).unwrap();
    let [mut from, first, second] = std::array::from_fn(|_| buffer());
    let places = [[from.0, first.0], [first.0, second.0]];
    // SAFETY: the shader is naga's, and has these two bindings and 8 bytes of settings. The kit
    // outlives the work, which is waited for before the bytes are read.
    unsafe {
        from.1.bytes_mut().copy_from_slice(&numbers(&[1, 2, 3, 4]));
        let pass = Pass::new(&mut kit, &shader(ADD), 8, &places).unwrap();
        let commands = kit.command_buffers(1).unwrap()[0];
        run(&card, commands, None, |job| {
            pass.record(job, 0, &numbers(&[10, 20]), [1, 1]);
            job.barrier(DRAWN, DRAWING);
            pass.record(job, 1, &numbers(&[100, 0]), [1, 1]);
            job.barrier(DRAWN, READING);
        });
        assert_eq!(first.1.bytes(), numbers(&[31, 32, 33, 34]));
        assert_eq!(second.1.bytes(), numbers(&[131, 132, 133, 134]));
    }
}

const WIDTH: u32 = 32;
const HEIGHT: u32 = 18;

/// The two planes of a picture on the card, for this crate and a copy.
fn planes(kit: &mut Kit, families: &[u32]) -> [Image; 2] {
    let mut plane = |format, width| {
        let extent = vk::Extent2D {
            width,
            height: HEIGHT,
        };
        let copied = vk::ImageUsageFlags::TRANSFER_SRC;
        kit.image(format, extent, copied, families).unwrap()
    };
    [
        plane(vk::Format::R8_UNORM, WIDTH),
        plane(vk::Format::R8G8_UNORM, WIDTH / 2),
    ]
}

/// Draws two pictures one after the other into the same images, and compares them.
fn draws_into_images(card: &Arc<Card>, families: &[u32]) {
    let mut kit = Kit::new(card);
    let bytes = (WIDTH * HEIGHT) as usize;
    let (levels, mut row) = kit.system_buffer(WIDTH as usize * 4, STORAGE).unwrap();
    let planes = planes(&mut kit, families);
    assert_eq!(planes[1].extent.width, WIDTH / 2);
    assert_eq!(planes[1].format, vk::Format::R8G8_UNORM);
    let copies = planes.map(|_| kit.system_buffer(bytes, TO).unwrap());
    let place: [Bound; 3] = [levels.into(), planes[0].into(), planes[1].into()];
    // SAFETY: as above; the shader has these three bindings and no settings.
    unsafe {
        let pass = Pass::new(&mut kit, &shader(DRAW), 0, &[place]).unwrap();
        let commands = kit.command_buffers(1).unwrap()[0];
        for start in [0, 50] {
            let across: Vec<u32> = (start..start + WIDTH).collect();
            row.bytes_mut().copy_from_slice(&numbers(&across));
            run(card, commands, None, |job| {
                job.renew(&planes, DRAWING);
                pass.record(job, 0, &[], [WIDTH.div_ceil(4), HEIGHT.div_ceil(4)]);
                job.barrier(DRAWN, DOWNLOADING);
                for (plane, (to, _)) in planes.iter().zip(&copies) {
                    let part = vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1);
                    let whole = vk::BufferImageCopy::default()
                        .image_subresource(part)
                        .image_extent(plane.extent.into());
                    let general = vk::ImageLayout::GENERAL;
                    let commands = job.commands();
                    (card.device()).cmd_copy_image_to_buffer(
                        commands,
                        plane.image,
                        general,
                        *to,
                        &[whole],
                    );
                }
                job.barrier(UPLOADED, READING);
            });
            let places = (0..HEIGHT).flat_map(|y| (0..WIDTH).map(move |x| (x, y)));
            let brightness: Vec<_> = places.clone().map(|(x, y)| (start + x + y) as u8).collect();
            assert_eq!(copies[0].1.bytes(), brightness);
            let of_pair = |(x, y)| if x % 2 == 0 { x / 2 } else { y + 100 } as u8;
            let colour: Vec<_> = places.map(of_pair).collect();
            assert_eq!(copies[1].1.bytes(), colour);
        }
    }
}

#[test]
fn a_shader_draws_into_images() {
    draws_into_images(&card(1), &[]);
}

#[test]
fn an_image_can_be_the_lanes_family_s_twice() {
    let card = card(1);
    // An application may name the family it has already, such as on a card with only one.
    draws_into_images(&card, &[card.family()]);
}

#[test]
fn a_pass_that_no_card_can_do_is_refused() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let buffer = kit.card_buffer(16, STORAGE).unwrap();
    let image = planes(&mut kit, &[])[0];
    let made = kit.len();
    let most = card.limits().max_push_constants_size;
    let add = shader(ADD);
    let mut new = |spirv: &[u8], settings, places: &[[Bound; 2]]| {
        // SAFETY: nothing of the shader is used, because each one is refused before.
        unsafe { Pass::new(&mut kit, spirv, settings, places) }.err()
    };
    let both = [buffer.into(), buffer.into()];
    let mixed = [buffer.into(), image.into()];
    assert!(matches!(new(b"WGSL", 8, &[both]), Some(Error::Wrong(_))));
    assert!(matches!(new(&add, 7, &[both]), Some(Error::Wrong(_))));
    assert!(matches!(
        new(&add, 8, &[both, mixed]),
        Some(Error::Wrong(_))
    ));
    assert!(matches!(new(&add, 8, &[]), Some(Error::Wrong(_))));
    assert!(matches!(
        new(&add, most + 4, &[both]),
        Some(Error::Unsupported(_))
    ));
    assert_eq!(kit.len(), made);
}
