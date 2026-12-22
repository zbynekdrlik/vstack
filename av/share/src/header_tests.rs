use super::*;
use rustix::io::Errno;
use std::mem::{offset_of, size_of};

const SPEC: ShareSpec = ShareSpec {
    width: 1920,
    height: 1080,
    format: PixelFormat::Yuv422,
    slots: 4,
};

/// Two programs built from different tags meet here: the version number guards that, and this pins
/// what a version means.
#[test]
fn the_layout_of_version_1() {
    assert_eq!(VERSION, 1);
    assert_eq!(&MAGIC.to_le_bytes(), b"VSTKSHR\x01");
    assert_eq!(offset_of!(Header, magic), 0);
    assert_eq!(offset_of!(Header, version), 8);
    assert_eq!(offset_of!(Header, width), 12);
    assert_eq!(offset_of!(Header, height), 16);
    assert_eq!(offset_of!(Header, format), 20);
    assert_eq!(offset_of!(Header, slot_count), 24);
    assert_eq!(offset_of!(Header, offered), 64, "its own cache line");
    assert_eq!(offset_of!(Header, slots), 128);
    assert_eq!(size_of::<SlotHeader>(), 64, "a cache line each");
    assert_eq!(offset_of!(SlotHeader, generation), 0);
    assert_eq!(offset_of!(SlotHeader, number), 8);
    assert_eq!(offset_of!(SlotHeader, grid_ns), 16);
    assert_eq!(offset_of!(SlotHeader, timeline_value), 24);
    let codes = [
        PixelFormat::Yuv422,
        PixelFormat::Yuv420,
        PixelFormat::Yuv444,
        PixelFormat::Rgba,
    ]
    .map(|f| f as u32);
    assert_eq!(codes, [1, 2, 3, 4]);
}

#[test]
fn a_reader_finds_the_writers_description() {
    for format in [
        PixelFormat::Yuv422,
        PixelFormat::Yuv420,
        PixelFormat::Yuv444,
        PixelFormat::Rgba,
    ] {
        for slots in [3, 8] {
            let spec = ShareSpec {
                format,
                slots,
                ..SPEC
            };
            let (fd, _map) = create(&spec).expect("create");
            assert_eq!(open(&fd).expect("open").1, spec);
        }
    }
}

#[test]
fn a_size_or_a_slot_count_out_of_range_is_refused() {
    let refused = |spec: ShareSpec| match create(&spec) {
        Err(ShareError::BadSpec(why)) => why,
        other => panic!("{spec:?}: {other:?}"),
    };
    for (width, height) in [(0, 1080), (1920, 0), (16_385, 1), (1, 16_385)] {
        let spec = ShareSpec {
            width,
            height,
            ..SPEC
        };
        assert_eq!(refused(spec), "a side of the picture is out of range");
    }
    for slots in [0, 2, 9] {
        assert_eq!(
            refused(ShareSpec { slots, ..SPEC }),
            "a share has 3 to 8 slots"
        );
    }
    let largest = ShareSpec {
        width: 16_384,
        height: 16_384,
        ..SPEC
    };
    create(&largest).expect("the largest");
}

/// The seals, not good manners, protect the writer: without SHRINK a reader's ftruncate kills it
/// with SIGBUS.
#[test]
fn a_reader_can_neither_write_nor_resize_the_header() {
    use rustix::fs::{fallocate, FallocateFlags};
    use rustix::mm::{mprotect, MprotectFlags};

    let (fd, map) = create(&SPEC).expect("create");
    assert_eq!(ftruncate(&fd, 0), Err(Errno::PERM), "shrink");
    assert_eq!(ftruncate(&fd, 8192), Err(Errno::PERM), "grow");
    assert_eq!(rustix::io::pwrite(&fd, b"x", 0), Err(Errno::PERM), "write");
    let punch = FallocateFlags::PUNCH_HOLE.union(FallocateFlags::KEEP_SIZE);
    assert_eq!(fallocate(&fd, punch, 0, 4096), Err(Errno::PERM), "empty");
    assert_eq!(
        fcntl_add_seals(&fd, SealFlags::WRITE),
        Err(Errno::PERM),
        "the seals are final"
    );
    // SAFETY: the file is a page long and sealed.
    let writable = unsafe { HeaderMap::new(fd.as_fd(), true) };
    let e = writable.expect_err("a writable mapping");
    assert_eq!(Errno::from_io_error(&e), Some(Errno::PERM));
    let (read, _) = open(&fd).expect("open");
    // SAFETY: the page `read` maps; the call has to fail, so it changes nothing.
    let turned = unsafe {
        mprotect(
            read.0.as_ptr().cast(),
            PAGE,
            MprotectFlags::READ | MprotectFlags::WRITE,
        )
    };
    assert_eq!(turned, Err(Errno::ACCESS), "a mapping turned writable");
    map.header().offered.0.store(5, Ordering::Relaxed);
    let seen = read.header().offered.0.load(Ordering::Relaxed);
    assert_eq!(seen, 5, "the writer still writes");
}

/// A sealed memfd of `len` bytes, its header changed by `change`.
fn foreign(len: usize, seals: SealFlags, change: impl FnOnce(&Header)) -> OwnedFd {
    let fd = memfd_create(
        "a-foreign-memfd",
        MemfdFlags::CLOEXEC.union(MemfdFlags::ALLOW_SEALING),
    )
    .expect("memfd");
    ftruncate(&fd, len as u64).expect("size");
    if len >= PAGE {
        // SAFETY: at least a page, and nobody shrinks the file.
        let map = unsafe { HeaderMap::new(fd.as_fd(), true) }.expect("map");
        let h = map.header();
        h.magic.store(MAGIC, Ordering::Relaxed);
        h.version.store(VERSION, Ordering::Relaxed);
        h.width.store(64, Ordering::Relaxed);
        h.height.store(36, Ordering::Relaxed);
        h.format.store(1, Ordering::Relaxed);
        h.slot_count.store(3, Ordering::Relaxed);
        change(h);
    }
    fcntl_add_seals(&fd, seals).expect("seal");
    fd
}

/// A reader maps what a stranger's socket hands it.
#[test]
fn memory_that_is_no_header_is_refused_before_it_is_used() {
    let shrink = SealFlags::SHRINK;
    let refused = |fd: OwnedFd| match open(&fd) {
        Err(ShareError::NotAShare(why) | ShareError::BadSpec(why)) => why,
        other => panic!("{other:?}"),
    };
    open(&foreign(PAGE, shrink, |_| {})).expect("a good one");
    assert_eq!(
        refused(foreign(PAGE, SealFlags::GROW, |_| {})),
        "the header can shrink"
    );
    let no_memfd = rustix::event::eventfd(0, rustix::event::EventfdFlags::CLOEXEC);
    assert_eq!(refused(no_memfd.expect("eventfd")), "the header can shrink");
    assert_eq!(
        refused(foreign(PAGE - 1, shrink, |_| {})),
        "the header is too small"
    );
    let changed = |change: fn(&Header)| refused(foreign(PAGE, shrink, change));
    let relaxed = Ordering::Relaxed;
    assert_eq!(
        changed(|h| h.magic.store(7, Ordering::Relaxed)),
        "no header"
    );
    assert_eq!(
        changed(|h| h.format.store(5, Ordering::Relaxed)),
        "an unknown pixel format"
    );
    // a count past the array must never be believed
    assert_eq!(
        changed(|h| h.slot_count.store(9, Ordering::Relaxed)),
        "a share has 3 to 8 slots"
    );
    let other_version = foreign(PAGE, shrink, |h| h.version.store(9, relaxed));
    assert!(matches!(
        open(&other_version),
        Err(ShareError::Version {
            writer: 9,
            reader: VERSION
        })
    ));
}

/// A reader connects again after each restart of the writer.
#[test]
fn a_dropped_mapping_is_unmapped() {
    let mapped = || {
        let maps = std::fs::read_to_string("/proc/self/smaps").expect("maps");
        maps.lines().filter(|l| l.contains("memfd:dropped")).count()
    };
    let fd = memfd_create("dropped", MemfdFlags::CLOEXEC).expect("memfd");
    ftruncate(&fd, PAGE as u64).expect("size");
    // SAFETY: a page long, and nobody shrinks the file.
    let map = unsafe { HeaderMap::new(fd.as_fd(), false) }.expect("map");
    assert_eq!(mapped(), 1);
    drop(map);
    assert_eq!(mapped(), 0);
}
