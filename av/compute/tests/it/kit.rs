use card_compute::ash::vk;
use card_compute::{Error, Kit, DOWNLOADING, READING, UPLOADED};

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
    // Nothing is drawn as a depth in this format.
    let depth = vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT;
    let refused = image(r8, 16, 9, depth);
    assert!(matches!(refused, Err(Error::Unsupported(_))), "{refused:?}");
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
fn stamps_tell_the_times_between_them() {
    let card = card(1);
    let mut kit = Kit::new(&card);
    let stamps = kit.stamps(2, 3).unwrap();
    let commands = kit.command_buffers(1).unwrap()[0];
    let buffer = kit.card_buffer(64 << 20, TO).unwrap();
    for stamps in stamps {
        let stamps = stamps.expect("lavapipe has time stamps");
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
        // Filling 64 MB takes longer than nothing.
        assert!(times[1] > times[0], "{times:?}");
    }
}
