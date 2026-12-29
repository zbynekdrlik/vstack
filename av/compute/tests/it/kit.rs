use card_compute::ash::vk;
use card_compute::{Error, Job, Kit, DOWNLOADING, READING, UPLOADED};

use crate::common::{card, run};

const FROM: vk::BufferUsageFlags = vk::BufferUsageFlags::TRANSFER_SRC;
const TO: vk::BufferUsageFlags = vk::BufferUsageFlags::TRANSFER_DST;

#[test]
fn bytes_go_to_the_card_and_come_back() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let sent: Vec<u8> = (0..=255).cycle().take(5000).collect();
    let (from, mut there) = kit.system_buffer(sent.len(), FROM).unwrap();
    let on_card = kit.card_buffer(sent.len(), FROM | TO).unwrap();
    let (to, back) = kit.system_buffer(sent.len(), TO).unwrap();
    assert_eq!((there.len(), back.len()), (5000, 5000));
    let commands = kit.command_buffers(1).unwrap()[0];
    let whole = [vk::BufferCopy::default().size(sent.len() as u64)];
    // SAFETY: the kit outlives the work, which is waited for before the bytes are read.
    unsafe {
        there.bytes_mut().copy_from_slice(&sent);
        run(&card, commands, None, |job| {
            (card.device()).cmd_copy_buffer(job.commands(), from, on_card, &whole);
            job.barrier(UPLOADED, DOWNLOADING);
            (card.device()).cmd_copy_buffer(job.commands(), on_card, to, &whole);
            job.barrier(UPLOADED, READING);
        });
        assert_eq!(back.bytes(), sent);
    }
}

#[test]
fn a_kit_is_taken_over_as_a_whole() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    assert!(kit.is_empty());
    kit.card_buffer(4, TO).unwrap();
    // The buffer and its memory.
    assert_eq!((kit.len(), kit.is_empty()), (2, false));
    let taken = kit.take();
    assert_eq!((taken.len(), kit.len()), (2, 0));
}

/// How much address space this process has, in bytes.
fn space() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("VmSize:"));
    let kilobytes = line.unwrap().trim().strip_suffix(" kB").unwrap();
    kilobytes.parse::<u64>().unwrap() * 1024
}

#[test]
fn a_dropped_kit_gives_its_memory_back() {
    const SIZE: usize = 64 << 20;
    let card = card(1);
    let before = space();
    let mut kit = Kit::new(&card);
    kit.system_buffer(SIZE, vk::BufferUsageFlags::STORAGE_BUFFER)
        .unwrap();
    kit.card_buffer(SIZE, vk::BufferUsageFlags::STORAGE_BUFFER)
        .unwrap();
    assert!(space() >= before + 2 * SIZE as u64);
    drop(kit);
    assert!(space() < before + SIZE as u64);
}

#[test]
fn a_buffer_of_nothing_is_refused() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let nothing = vk::BufferUsageFlags::empty();
    let wrong = |e| matches!(e, Error::Wrong(_));
    assert!(kit.card_buffer(0, TO).is_err_and(wrong));
    assert!(kit.system_buffer(4, nothing).is_err_and(wrong));
    assert!(kit.is_empty());
}

#[test]
fn a_buffer_is_for_shaders_and_copies() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let shaders = vk::BufferUsageFlags::STORAGE_BUFFER;
    assert!(kit.card_buffer(4, shaders | FROM | TO).is_ok());
    let made = kit.len();
    let address = vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
    for usage in [address, shaders | address] {
        let refused = kit.card_buffer(4, usage);
        assert!(matches!(refused, Err(Error::Wrong(_))), "{refused:?}");
    }
    assert_eq!(kit.len(), made);
}

#[test]
fn a_buffer_is_not_longer_than_the_card_allows() {
    let card = card(1);
    let mut of_memory = vk::PhysicalDeviceVulkan11Properties::default();
    let mut of_buffers = vk::PhysicalDeviceVulkan13Properties::default();
    let mut properties = vk::PhysicalDeviceProperties2::default()
        .push_next(&mut of_memory)
        .push_next(&mut of_buffers);
    // SAFETY: the card belongs to the instance.
    unsafe { (card.instance()).get_physical_device_properties2(card.physical(), &mut properties) };
    let longest = of_buffers.max_buffer_size as usize;
    let most = of_memory.max_memory_allocation_size as usize;
    assert!(most < longest, "this card shows only one of the two limits");
    let mut kit = Kit::new(&card);
    let mut refused = |bytes| match kit.card_buffer(bytes, TO) {
        Err(Error::Unsupported(what)) => Some(what),
        other => other.map(|_| None).unwrap(),
    };
    assert_eq!(refused(longest + 1), Some("a buffer of this size"));
    for bytes in [longest, most + 1] {
        assert_eq!(refused(bytes), Some("so much memory at once"));
    }
    assert_eq!(refused(most), None);
}

#[test]
fn an_image_the_card_has_not_is_refused() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let nothing = vk::ImageUsageFlags::empty();
    let mut image = |format, width, height, besides| {
        kit.image(format, vk::Extent2D { width, height }, besides, &[])
    };
    let r8 = vk::Format::R8_UNORM;
    assert!(image(r8, 16, 9, nothing).is_ok());
    let most = card.limits().max_image_dimension2_d;
    assert!(image(r8, most, 1, nothing).is_ok());
    assert!(image(r8, 1, most, nothing).is_ok());
    for (width, height) in [(0, 9), (16, 0)] {
        assert!(matches!(
            image(r8, width, height, nothing),
            Err(Error::Wrong(_))
        ));
    }
    for (width, height) in [(most + 1, 1), (1, most + 1)] {
        let refused = image(r8, width, height, nothing);
        assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
    }
    // No shader writes such pixels, also when somebody asks for it once more.
    let shared = vk::Format::E5B9G9R9_UFLOAT_PACK32;
    for besides in [nothing, vk::ImageUsageFlags::STORAGE] {
        let refused = image(shared, 16, 9, besides);
        assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
    }
    let of_two_planes = vk::Format::G8_B8R8_2PLANE_420_UNORM;
    let refused = image(of_two_planes, 16, 8, nothing);
    assert!(matches!(refused, Err(Error::Wrong(_))), "{refused:?}");
    let copied = vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::TRANSFER_DST;
    assert!(image(r8, 16, 9, copied).is_ok());
    let refused = image(r8, 16, 9, copied | vk::ImageUsageFlags::COLOR_ATTACHMENT);
    assert!(matches!(refused, Err(Error::Wrong(_))), "{refused:?}");
}

#[test]
fn an_image_is_for_families_that_are_there() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    // SAFETY: the card belongs to the instance.
    let families =
        unsafe { (card.instance()).get_physical_device_queue_family_properties(card.physical()) };
    let extent = vk::Extent2D {
        width: 16,
        height: 9,
    };
    let mut image = |family| {
        let nothing = vk::ImageUsageFlags::empty();
        kit.image(vk::Format::R8_UNORM, extent, nothing, &[family])
    };
    let last = families.len() as u32 - 1;
    assert!(image(last).is_ok());
    let refused = image(last + 1);
    assert!(matches!(refused, Err(Error::Wrong(_))), "{refused:?}");
}

#[test]
fn commands_and_stamps_are_as_many_as_asked_for() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    assert_eq!(kit.command_buffers(3).unwrap().len(), 3);
    let stamps = kit.stamps(3, 4).unwrap();
    assert_eq!(stamps.iter().flatten().count(), 3);
    assert_eq!(kit.stamps(1, 16).unwrap().len(), 1);
    assert_eq!(kit.stamps(1, 2).unwrap().len(), 1);
    let made = kit.len();
    assert!(matches!(kit.command_buffers(0), Err(Error::Wrong(_))));
    for (places, each) in [(0, 4), (1, 0), (1, 1), (1, 17), (usize::MAX, 2)] {
        assert!(matches!(kit.stamps(places, each), Err(Error::Wrong(_))));
    }
    assert_eq!(kit.len(), made);
}

#[test]
fn commands_begin_anew_after_a_job_that_was_dropped() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let (buffer, bytes) = kit.system_buffer(4, TO).unwrap();
    let commands = kit.command_buffers(1).unwrap()[0];
    let whole = vk::WHOLE_SIZE;
    // SAFETY: the kit outlives the work, which is waited for before the bytes are read.
    unsafe {
        {
            let job = Job::begin(&card, commands, None).unwrap();
            (card.device()).cmd_fill_buffer(job.commands(), buffer, 0, whole, 1);
        }
        run(&card, commands, None, |job| {
            (card.device()).cmd_fill_buffer(job.commands(), buffer, 0, whole, 0x0202_0202);
            job.barrier(UPLOADED, READING);
        });
        assert_eq!(bytes.bytes(), [2; 4]);
    }
}

#[test]
fn stamps_tell_the_times_between_them() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let stamps = kit.stamps(2, 3).unwrap();
    let commands = kit.command_buffers(1).unwrap()[0];
    let buffer = kit.card_buffer(64 << 20, TO).unwrap();
    for stamps in stamps {
        let stamps = stamps.expect("lavapipe has time stamps");
        let fill = || {
            // SAFETY: the kit outlives the work, which is waited for before anything is used again.
            let times: [_; 2] = unsafe {
                run(&card, commands, Some(stamps), |job| {
                    job.stamp(1);
                    let whole = vk::WHOLE_SIZE;
                    (card.device()).cmd_fill_buffer(job.commands(), buffer, 0, whole, 7);
                    job.stamp(2);
                });
                assert!(matches!(stamps.read::<1>(&card), Err(Error::Wrong(_))));
                assert!(matches!(stamps.read::<3>(&card), Err(Error::Wrong(_))));
                stamps.read(&card).unwrap()
            };
            times
        };
        // A busy machine can stop the software card between any two stamps, but not each time.
        let all: Vec<_> = (0..5).map(|_| fill()).collect();
        let [nothing, filling] = [0, 1].map(|n| all.iter().map(|times| times[n]).min());
        // Filling 64 MB takes longer than nothing.
        assert!(filling > nothing, "{all:?}");
    }
}
