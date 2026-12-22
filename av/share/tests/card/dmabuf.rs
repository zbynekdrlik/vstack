//! Pictures in DMA-BUFs, as Chromium hands them over: drawn by another program, or refused.

use std::os::fd::{AsFd, OwnedFd};

use card_share::vulkan::ash::vk;
use card_share::vulkan::{CardError, DmaBuf, DmaBufImage, DMA_BUF_EXTENSIONS, REQUIRED_EXTENSIONS};

use super::{descriptors, Base, Program};
use crate::foreign::{modifiers, BGRA, RGBA};
use crate::gpu::{Entry, Gpu};
use crate::pictures::{image_to_buffer, is_pattern};

/// No side is a multiple of anything a card likes.
const SIZE: (u32, u32) = (326, 182);
const LINEAR: u64 = 0;

fn open_gpu() -> Gpu {
    let extensions = [&REQUIRED_EXTENSIONS[..], &DMA_BUF_EXTENSIONS].concat();
    let none = vk::QueueFlags::empty();
    Gpu::open_with(vk::QueueFlags::GRAPHICS, none, &extensions)
}

/// Another program's picture; it lives as long as that program or `fd`.
struct Foreign {
    _program: Program,
    fd: OwnedFd,
    format: vk::Format,
    modifier: u64,
    offset: u64,
    stride: u32,
}

impl Foreign {
    fn new(base: &Base, format: vk::Format, modifier: u64) -> Self {
        let format_name = if format == BGRA { "bgra" } else { "rgba" };
        let (w, h) = (SIZE.0.to_string(), SIZE.1.to_string());
        let m = modifier.to_string();
        let mut program = base.start("dmabuf", &[format_name, &w, &h, &m]);
        let line = program.line();
        let said: Vec<u64> = line
            .split_whitespace()
            .map(|n| n.parse().expect("a number"))
            .collect();
        let [fd, offset, stride] = said[..] else {
            panic!("{line:?}");
        };
        use rustix::process::{pidfd_getfd, pidfd_open, Pid, PidfdFlags, PidfdGetfdFlags};
        let pid = Pid::from_child(&program.child);
        let pid = pidfd_open(pid, PidfdFlags::empty()).expect("the program");
        let fd = pidfd_getfd(pid, fd as i32, PidfdGetfdFlags::empty()).expect("its buffer");
        Self {
            _program: program,
            fd,
            format,
            modifier,
            offset,
            stride: stride as u32,
        }
    }

    fn picture(&self) -> DmaBuf<'_> {
        DmaBuf {
            width: SIZE.0,
            height: SIZE.1,
            format: self.format,
            modifier: self.modifier,
            fd: self.fd.as_fd(),
            offset: self.offset,
            stride: self.stride,
        }
    }
}

fn import(gpu: &Gpu, picture: &DmaBuf) -> Result<DmaBufImage, CardError> {
    // SAFETY: the device has the extensions, and every caller waits for its work before the drop. A
    // wrong description is what some tests are about; the driver looks at it before it uses it.
    unsafe { DmaBufImage::import(&gpu.card(Entry::Ash), picture) }
}

fn read(gpu: &Gpu, image: &DmaBufImage) -> Vec<u8> {
    image_to_buffer(gpu, &image.plane(), |commands| {
        let read = vk::AccessFlags::TRANSFER_READ;
        // SAFETY: `commands` is being recorded; the other program waited for its own work.
        unsafe {
            image.record_acquire(commands, gpu.family, vk::PipelineStageFlags::TRANSFER, read)
        };
    })
}

/// Every byte, the alpha too, in every arrangement this card knows.
#[test]
fn another_programs_picture_arrives_in_every_modifier_of_the_card() {
    let gpu = open_gpu();
    for format in [BGRA, RGBA] {
        let all = modifiers(&gpu, format);
        assert!(all.contains(&LINEAR), "{all:x?}");
        assert!(all.len() > 1, "a tiled one, as Chromium gives: {all:x?}");
        for modifier in all {
            let base = Base::new();
            let foreign = Foreign::new(&base, format, modifier);
            let image = import(&gpu, &foreign.picture()).expect("import");
            let p = image.plane();
            assert_eq!(
                (p.format, p.extent.width, p.extent.height),
                (format, SIZE.0, SIZE.1)
            );
            let bytes = read(&gpu, &image);
            assert!(is_pattern(&bytes, 1, SIZE.0), "{format:?} {modifier:#x}");
            assert!(
                !is_pattern(&bytes, 2, SIZE.0),
                "the comparison sees another picture"
            );
        }
    }
}

/// CEF closes its descriptor itself, and a page brings 60 pictures a second.
#[test]
fn many_pictures_take_no_memory_and_no_descriptors() {
    let gpu = open_gpu();
    let base = Base::new();
    let tiled = modifiers(&gpu, BGRA).into_iter().find(|m| *m != LINEAR);
    let foreign = Foreign::new(&base, BGRA, tiled.expect("a tiled one"));
    let mut settled = None;
    for round in 0..300 {
        let image = import(&gpu, &foreign.picture()).expect("import");
        if round % 100 == 0 {
            assert!(is_pattern(&read(&gpu, &image), 1, SIZE.0), "{round}");
        }
        drop(image);
        // a refused one keeps nothing either
        let wrong = DmaBuf {
            stride: 1,
            ..foreign.picture()
        };
        assert!(import(&gpu, &wrong).is_err());
        if round == 10 {
            settled = Some(descriptors());
        }
    }
    let open = settled.expect("the 11th round");
    assert!(descriptors() < open + 10, "{} {open}", descriptors());
}

#[test]
fn a_picture_the_card_cannot_read_is_refused() {
    let gpu = open_gpu();
    let base = Base::new();
    let foreign = Foreign::new(&base, BGRA, LINEAR);
    let good = foreign.picture();
    // Chromium's "no modifier", and one of Intel's
    for modifier in [0x00ff_ffff_ffff_ffff, 0x0100_0000_0000_0001] {
        match import(&gpu, &DmaBuf { modifier, ..good }) {
            Err(CardError::Modifier(m)) => assert_eq!(m, modifier),
            other => panic!("{other:?}"),
        }
    }
    for (what, picture) in [
        ("no width", DmaBuf { width: 0, ..good }),
        ("no height", DmaBuf { height: 0, ..good }),
        (
            "too wide",
            DmaBuf {
                width: 1 << 20,
                stride: 4 << 20,
                ..good
            },
        ),
        (
            "longer than its buffer",
            DmaBuf {
                height: 8192,
                ..good
            },
        ),
        (
            "a short stride",
            DmaBuf {
                stride: 256,
                ..good
            },
        ),
        (
            "behind its buffer",
            DmaBuf {
                offset: 1 << 30,
                ..good
            },
        ),
    ] {
        let got = import(&gpu, &picture);
        assert!(got.is_err(), "{what}: {got:?}");
    }
    let file = tempfile::tempfile().expect("a file");
    file.set_len(1 << 20).expect("its length");
    let got = import(
        &gpu,
        &DmaBuf {
            fd: file.as_fd(),
            ..good
        },
    );
    assert!(got.is_err(), "not a DMA-BUF: {got:?}");
    assert!(is_pattern(
        &read(&gpu, &import(&gpu, &good).expect("import")),
        1,
        SIZE.0
    ));
}

#[test]
fn a_device_without_the_extensions_is_refused() {
    let gpu = Gpu::drawing();
    let base = Base::new();
    let foreign = Foreign::new(&base, BGRA, LINEAR);
    match import(&gpu, &foreign.picture()) {
        Err(CardError::NotEnabled(what)) => assert_eq!(what, "VK_EXT_image_drm_format_modifier"),
        other => panic!("{other:?}"),
    }
}
