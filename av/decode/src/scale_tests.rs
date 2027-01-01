//! On the Vulkan that computes on the processor (Ubuntu's `mesa-vulkan-drivers`). Without it these
//! tests fail.

use std::time::Duration;

use card_compute::{Choice, Found, Wants, DOWNLOADING, DRAWING, DRAWN, READING, UPLOADED};

use super::*;

/// The brightness, and the colour with two bytes for each sample.
type Planes = [Vec<u8>; 2];

fn card() -> Arc<Card> {
    let wants = |found: &Found| {
        let family = found.family(vk::QueueFlags::COMPUTE, vk::QueueFlags::empty())?;
        Some(Wants::lanes(family, [1.0]))
    };
    // SAFETY: nothing is wanted beside a lane.
    let card = unsafe { Card::open(c"card-decode's tests", &Choice::Software, wants) };
    Arc::new(card.expect("Vulkan on the processor (mesa-vulkan-drivers)"))
}

/// The copies between a buffer, with one plane after the other, and the images.
fn regions(images: &[Image; 2]) -> [vk::BufferImageCopy; 2] {
    let luma = images[0].extent.width * images[0].extent.height;
    [0, 1].map(|plane| {
        let layers = vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .layer_count(1);
        vk::BufferImageCopy::default()
            .buffer_offset(u64::from(luma) * plane as u64)
            .image_subresource(layers)
            .image_extent(images[plane].extent.into())
    })
}

/// Draws the picture at the size `to`.
fn scaled(picture: &Planes, from: (u32, u32), to: (u32, u32)) -> Planes {
    let card = card();
    let extent = |(width, height)| vk::Extent2D { width, height };
    let scaler = Scaler::new(&card, extent(from), extent(to)).expect("the scaler");
    assert!(scaler.is_for(extent(from)) && !scaler.is_for(extent((from.0 + 2, from.1))));
    let mut kit = Kit::new(&card);
    let bytes = |(width, height): (u32, u32)| (width * height * 3 / 2) as usize;
    let (upload, mut up) = kit
        .system_buffer(bytes(from), vk::BufferUsageFlags::TRANSFER_SRC)
        .expect("a buffer");
    let (download, down) = kit
        .system_buffer(bytes(to), vk::BufferUsageFlags::TRANSFER_DST)
        .expect("a buffer");
    // SAFETY: the card does not use the buffer yet.
    unsafe { up.bytes_mut() }.copy_from_slice(&picture.concat());
    let commands = kit.command_buffers(1).expect("commands")[0];
    let general = vk::ImageLayout::GENERAL;
    // SAFETY: everything is of this card, and it is done with it before this function ends. The
    // buffers are as long as the planes together.
    unsafe {
        let job = Job::begin(&card, commands, None).expect("a job");
        job.renew(&scaler.decoded, UPLOADED);
        for (image, region) in scaler.decoded.iter().zip(regions(&scaler.decoded)) {
            (card.device()).cmd_copy_buffer_to_image(
                commands,
                upload,
                image.image,
                general,
                &[region],
            );
        }
        job.barrier(UPLOADED, DRAWING);
        job.renew(&scaler.new, DRAWN);
        scaler.record(&job);
        job.barrier(DRAWN, DOWNLOADING);
        for (image, region) in scaler.new.iter().zip(regions(&scaler.new)) {
            (card.device()).cmd_copy_image_to_buffer(
                commands,
                image.image,
                general,
                download,
                &[region],
            );
        }
        job.barrier(UPLOADED, READING);
        let number = job.submit(0, &[], &[]).expect("the card takes it");
        (card.wait_for(0, number, Duration::from_secs(20))).expect("the card draws");
    }
    // SAFETY: the card is done with it.
    let all = unsafe { down.bytes() };
    let (luma, colour) = all.split_at((to.0 * to.1) as usize);
    [luma.to_vec(), colour.to_vec()]
}

/// A picture with this brightness and these two colours at each place of the brightness. The colour
/// is taken where H.264 has it: on the left column, between the two rows.
fn picture(
    (width, height): (u32, u32),
    brightness: impl Fn(f32, f32) -> f32,
    colour: impl Fn(f32, f32) -> [f32; 2],
) -> Planes {
    let byte = |value: f32| value.round() as u8;
    let luma = (0..width * height).map(|n| {
        byte(brightness(
            (n % width) as f32 + 0.5,
            (n / width) as f32 + 0.5,
        ))
    });
    let (across, down) = (width / 2, height / 2);
    let places = (0..across * down).map(|n| ((n % across) * 2, (n / across) * 2));
    let both = places.flat_map(|(x, y)| colour(x as f32 + 0.5, y as f32 + 1.0).map(byte));
    [luma.collect(), both.collect()]
}

fn furthest(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    (a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max()).expect("samples")
}

/// Everything but the samples at the edges, which cover something beyond the picture.
fn inside(plane: &[u8], row: usize, sample: usize) -> Vec<u8> {
    let rows = plane.len() / row;
    let rows = plane.chunks(row).skip(2).take(rows - 4);
    rows.flat_map(|row| row[2 * sample..row.len() - 2 * sample].to_vec())
        .collect()
}

#[test]
fn the_same_size_is_the_same_picture() {
    let noise = |x: f32, y: f32| (x * 97.0 + y * 31.0) % 256.0 - 0.5;
    let size = (48, 34);
    let old = picture(size, noise, |x, y| [noise(y, x), noise(x + y, x)]);
    assert_eq!(scaled(&old, size, size), old);
}

/// As 3840x2160 becomes 1920x1080.
#[test]
fn half_the_size_is_the_mean_of_two_by_two() {
    // Lines of one sample, black and white, and steps of two samples.
    let size = (64, 40);
    let lines = |x: f32, y: f32| {
        let (x, y) = (x as u32, y as u32);
        if y < 20 {
            (x % 2 * 200) as f32
        } else {
            (x / 2 * 7 % 256) as f32
        }
    };
    let old = picture(size, lines, |_, _| [90.0, 160.0]);
    let [luma, colour] = scaled(&old, size, (32, 20));
    let want: Vec<u8> = (0..32 * 20)
        .map(|n| if n < 320 { 100 } else { (n % 32 * 7) as u8 })
        .collect();
    assert_eq!(luma, want);
    assert!(colour.chunks(2).all(|sample| sample == [90, 160]));
}

/// A slope stays the same slope, so nothing moved: neither the brightness nor the colour.
#[test]
fn nothing_moves_at_any_size() {
    let sizes = [(96, 54), (64, 40), (144, 80), (62, 38), (30, 18), (96, 20)];
    let old = (96, 54);
    for new in sizes {
        let slopes = |size: (u32, u32)| {
            let (right, down) = (200.0 / size.0 as f32, 200.0 / size.1 as f32);
            picture(
                size,
                move |x, y| 20.0 + (x * right + y * down) / 2.0,
                move |x, y| [20.0 + x * right, 20.0 + y * down],
            )
        };
        let (drawn, want) = (scaled(&slopes(old), old, new), slopes(new));
        let row = new.0 as usize;
        for (drawn, want, sample) in [(&drawn[0], &want[0], 1), (&drawn[1], &want[1], 2)] {
            let (drawn, want) = (inside(drawn, row, sample), inside(want, row, sample));
            let off = furthest(&drawn, &want);
            assert!(off <= 1, "{old:?} to {new:?}: {off}");
        }
    }
}

#[test]
fn a_larger_picture_goes_evenly_from_sample_to_sample() {
    // One step from black to white, drawn four times as large.
    let (old, new) = ((16, 16), (64, 64));
    let step = picture(
        old,
        |x, _| if x < 8.0 { 0.0 } else { 240.0 },
        |_, _| [128.0; 2],
    );
    let [luma, _] = scaled(&step, old, new);
    let row = &luma[..64];
    // Between the middles of the two samples, at 30 and 34.
    assert!(row[..30].iter().all(|b| *b == 0) && row[34..].iter().all(|b| *b == 240));
    assert_eq!(row[30..34], [30, 90, 150, 210]);
}
