//! The shader, on the Vulkan that computes on the processor (Ubuntu's `mesa-vulkan-drivers`). Without
//! it these tests fail.

use std::sync::Arc;
use std::time::Duration;

use card_compute::{Card, Choice, Found, Job, Kit, Wants, DOWNLOADING, READING, UPLOADED, USING};

use super::*;

fn card() -> Arc<Card> {
    let wants = |found: &Found| {
        let family = found.family(vk::QueueFlags::COMPUTE, vk::QueueFlags::empty())?;
        Some(Wants {
            extensions: vec![khr::push_descriptor::NAME],
            ..Wants::lanes(family, [1.0])
        })
    };
    // SAFETY: the extension has no feature and is named once.
    let card = unsafe { Card::open(c"card-encode's tests", &Choice::Software, wants) };
    Arc::new(card.expect("Vulkan on the processor (mesa-vulkan-drivers)"))
}

/// The rows of the map of this picture, one byte for each number as NVIDIA's cards take it.
fn map<const ACROSS: usize, const DOWN: usize>(
    size: (u32, u32),
    brightness: impl Fn(u32, u32) -> u8,
) -> [[i32; ACROSS]; DOWN] {
    map_in(vk::Format::R8_SINT, size, brightness)
}

/// The same in a format, made twice over with another picture before it.
fn map_in<const ACROSS: usize, const DOWN: usize>(
    format: vk::Format,
    (width, height): (u32, u32),
    brightness: impl Fn(u32, u32) -> u8,
) -> [[i32; ACROSS]; DOWN] {
    let card = card();
    let extent = |width, height| vk::Extent2D { width, height };
    let (size, map_size) = (extent(width, height), extent(ACROSS as u32, DOWN as u32));
    let in_word = in_word(pfvk::Format::from_raw(format.as_raw())).expect("a map's format");
    let form = Form {
        size: map_size,
        in_word,
    };
    // SAFETY: a live device with the extension; this function waits for its work.
    let mapper =
        unsafe { Mapper::new(card.instance(), card.physical(), card.device(), size, form) };
    let mapper = mapper.expect("the mapper");
    let mut kit = Kit::new(&card);
    let copied = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
    let mut image = |format, size| kit.image(format, size, copied, &[]).expect("an image");
    let picture = image(vk::Format::R8_UNORM, size);
    let to = image(format, map_size);
    let (upload, mut up) = kit
        .system_buffer(
            (width * height) as usize,
            vk::BufferUsageFlags::TRANSFER_SRC,
        )
        .expect("a buffer");
    let each = 4 / in_word as usize;
    let (download, down) = kit
        .system_buffer(ACROSS * DOWN * each, vk::BufferUsageFlags::TRANSFER_DST)
        .expect("a buffer");
    let commands = kit.command_buffers(1).expect("commands")[0];
    let general = vk::ImageLayout::GENERAL;
    for real in [false, true] {
        // SAFETY: the card does not use the buffer now.
        for (n, sample) in unsafe { up.bytes_mut() }.iter_mut().enumerate() {
            let n = n as u32;
            *sample = if real {
                brightness(n % width, n / width)
            } else {
                255 - n as u8
            };
        }
        // SAFETY: everything is of this card, which is done with it when it is waited for.
        unsafe {
            let job = Job::begin(&card, commands, None).expect("a job");
            job.renew(&[picture], UPLOADED);
            let all = copy(0, [width, height]);
            (card.device()).cmd_copy_buffer_to_image(
                commands,
                upload,
                picture.image,
                general,
                &[all],
            );
            job.barrier(UPLOADED, USING);
            mapper.record(commands, picture.image, to.image, general);
            job.barrier(UPLOADED, DOWNLOADING);
            (card.device()).cmd_copy_image_to_buffer(
                commands,
                to.image,
                general,
                download,
                &[copy(0, [ACROSS as u32, DOWN as u32])],
            );
            job.barrier(UPLOADED, READING);
            let number = job.submit(0, &[], &[]).expect("the card takes it");
            (card.wait_for(0, number, Duration::from_secs(20))).expect("the card computes");
            // the validation layer that CI has does not follow the wait above
            (card.device().device_wait_idle()).expect("the card is idle");
        }
    }
    // SAFETY: the card is done with it.
    let bytes = unsafe { down.bytes() };
    let number = |n: usize| match bytes[n * each..][..each] {
        [a] => (a as i8).into(),
        [a, b] => i16::from_le_bytes([a, b]).into(),
        [a, b, c, d] => i32::from_le_bytes([a, b, c, d]),
        _ => unreachable!("one, two or four bytes"),
    };
    std::array::from_fn(|y| std::array::from_fn(|x| number(y * ACROSS + x)))
}

/// Four different squares in a word and two words in a row, in two rows.
#[test]
fn only_dark_places_stay_as_fine_as_the_rate_has_it() {
    let brightness = [[16, 40, 41, 43], [48, 50, 53, 58], [60, 255, 0, 45]];
    let map: [[i32; 8]; 2] = map((128, 32), |x, y| {
        let square = (y / 16 * 8 + x / 16) as usize;
        brightness[square / 4 % 3][square % 4]
    });
    assert_eq!(map[0], [0, 0, 0, 1, 2, 2, 3, 4]);
    assert_eq!(map[1], [4, 4, 0, 1, 0, 0, 0, 1]);
}

/// Samples of 30 a little up and a little down, by so much: that is the root of their variance.
#[test]
fn only_flat_places_stay_as_fine_as_the_rate_has_it() {
    let map: [[i32; 6]; 1] = map((96, 16), |x, y| {
        let by = [0, 2, 3, 4, 5, 30][x as usize / 16];
        if (x + y) % 2 == 0 {
            30 + by
        } else {
            30 - by
        }
    });
    // variances of 0, 4, 9, 16, 25 and 900
    assert_eq!(map, [[0, 0, 0, 2, 4, 4]]);
}

/// One bright sample in a dark square, and squares of the brightest and the darkest there are.
#[test]
fn a_dark_place_with_something_in_it_is_not_flat() {
    let map: [[i32; 4]; 1] = map((64, 16), |x, y| match x / 16 {
        0 => 255 * u8::from((x, y) == (3, 15)),
        1 => 255 * ((x + y) % 2) as u8,
        2 => 255,
        _ => 0,
    });
    assert_eq!(map, [[4, 4, 4, 0]]);
}

/// A picture that ends within a square, as 1080 lines do. The square counts as what there is of it.
/// The encoder's own picture ends with a square, or goes on.
#[test]
fn the_squares_at_the_edges_count_what_is_there() {
    let map: [[i32; 4]; 3] = map((38, 20), |x, y| if x >= 32 || y >= 16 { 30 } else { 200 });
    assert_eq!(map, [[4, 4, 0, 4], [0, 0, 0, 4], [4, 4, 4, 4]]);
}

/// AMD's cards take numbers of two or of four bytes, whose rows end within a word or with it.
#[test]
fn a_map_has_the_same_numbers_in_every_format() {
    let brightness = |x, y| 40 + (x / 16 * 5 + y / 16 * 10) as u8;
    for format in [
        vk::Format::R8_SINT,
        vk::Format::R16_SINT,
        vk::Format::R32_SINT,
    ] {
        let map: [[i32; 5]; 3] = map_in(format, (80, 48), brightness);
        let want = [[0, 1, 2, 3, 4], [2, 3, 4, 4, 4], [4; 5]];
        assert_eq!(map, want, "{format:?}");
    }
}

/// How much address space this process has, in bytes.
fn space() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").expect("Linux");
    let line = status.lines().find_map(|line| line.strip_prefix("VmSize:"));
    let kilobytes = line.expect("its size").trim().strip_suffix(" kB");
    kilobytes
        .expect("in kB")
        .parse::<usize>()
        .expect("a number")
        * 1024
}

/// A program that runs for weeks makes many encoders.
#[test]
fn what_is_dropped_gives_its_memory_back() {
    let card = card();
    let made = |side| {
        let of = |side| vk::Extent2D {
            width: side,
            height: side,
        };
        // SAFETY: a live device with the extension, and the card is given nothing to do.
        let mapper = unsafe {
            Mapper::new(
                card.instance(),
                card.physical(),
                card.device(),
                of(side),
                Form {
                    size: of(side / 16),
                    in_word: 4,
                },
            )
        };
        mapper.expect("the mapper")
    };
    let before = space();
    let large = made(8192);
    assert!(space() >= before + (64 << 20));
    drop(large);
    assert!(space() < before + (32 << 20));

    (0..50).for_each(|_| drop(made(16)));
    let before = space();
    (0..400).for_each(|_| drop(made(16)));
    let more = space().saturating_sub(before);
    assert!(more < 1 << 20, "{more} bytes");
}

#[test]
fn a_card_has_to_take_the_maps_that_are_made() {
    let square = |width, height| pfvk::Extent2D { width, height };
    let good = QuantizationMapSupport {
        format: pfvk::Format::R8_SINT,
        block: square(16, 16),
        min_qp_delta: 0,
        max_qp_delta: 4,
        tiling: pfvk::ImageTiling::LINEAR,
        max_extent: square(80, 45),
    };
    assert!(fits(&good, 1280, 720));
    assert!(!fits(&good, 1282, 720));
    assert!(!fits(&good, 1280, 722));
    let amds = QuantizationMapSupport {
        format: pfvk::Format::R32_SINT,
        min_qp_delta: -51,
        max_qp_delta: 51,
        tiling: pfvk::ImageTiling::OPTIMAL,
        ..good
    };
    // Until one of them has been tried (vstack#249).
    assert!(!fits(&amds, 1280, 720));
    let bad = [
        QuantizationMapSupport {
            format: pfvk::Format::R8_UINT,
            ..good
        },
        QuantizationMapSupport {
            block: square(16, 32),
            ..good
        },
        QuantizationMapSupport {
            min_qp_delta: 1,
            ..good
        },
        QuantizationMapSupport {
            max_qp_delta: 3,
            ..good
        },
    ];
    for card in bad {
        assert!(!fits(&card, 1280, 720), "{card:?}");
    }
}

/// A picture of 1922x1080 is 1936x1088 for the encoder: 121x68 squares.
#[test]
fn the_form_of_a_streams_maps_is_the_librarys() {
    let size = |width, height| pfvk::Extent2D { width, height };
    let form = |format| {
        let support = QuantizationMapSupport {
            format,
            block: size(16, 16),
            min_qp_delta: -51,
            max_qp_delta: 51,
            tiling: pfvk::ImageTiling::OPTIMAL,
            max_extent: size(256, 256),
        };
        let form = Form::of(&QuantizationMap {
            image: pfvk::Image::null(),
            extent: size(121, 68),
            support,
        })?;
        Some((form.size.width, form.size.height, form.in_word))
    };
    assert_eq!(form(pfvk::Format::R8_SINT), Some((121, 68, 4)));
    assert_eq!(form(pfvk::Format::R16_SINT), Some((121, 68, 2)));
    assert_eq!(form(pfvk::Format::R32_SINT), Some((121, 68, 1)));
    assert_eq!(form(pfvk::Format::R8_UINT), None);
}
