//! What a reader accepts as a tap's memory: it maps what a stranger's socket hands it.

use super::*;
use rustix::fs::{fcntl_add_seals, ftruncate, memfd_create, MemfdFlags};

/// A sealed memfd of `len` bytes whose header says `version` and `width x height`.
fn memory(len: usize, seals: SealFlags, header: Option<(u32, u32, u32)>) -> OwnedFd {
    let fd = memfd_create(
        "a-foreign-memfd",
        MemfdFlags::CLOEXEC.union(MemfdFlags::ALLOW_SEALING),
    )
    .expect("memfd");
    ftruncate(&fd, len as u64).expect("size");
    if let Some((version, width, height)) = header {
        // SAFETY: `len` is at least a page here, and nobody shrinks the file.
        let map = unsafe { Map::new(fd.as_fd(), len, true) }.expect("map");
        let h = map.header();
        h.magic.store(MAGIC, Ordering::Relaxed);
        h.version.store(version, Ordering::Relaxed);
        h.width.store(width, Ordering::Relaxed);
        h.height.store(height, Ordering::Relaxed);
    }
    fcntl_add_seals(&fd, seals).expect("seal");
    fd
}

fn refused(fd: &OwnedFd) -> &'static str {
    match map_frames(fd) {
        Err(TapError::NotATap(why)) => why,
        other => panic!("{other:?}"),
    }
}

#[test]
fn memory_that_is_no_tap_is_refused_before_it_is_used() {
    let whole = Geometry::new(64, 36).expect("a size").file_len();
    let good = Some((VERSION, 64, 36));
    let can_shrink = memory(whole, SealFlags::GROW, good);
    assert_eq!(refused(&can_shrink), "the memory can shrink");
    let shrink = SealFlags::SHRINK;
    assert_eq!(
        refused(&memory(PAGE - 1, shrink, None)),
        "the memory is too small"
    );
    assert_eq!(refused(&memory(0, shrink, None)), "the memory is too small");
    assert_eq!(refused(&memory(PAGE, shrink, None)), "no header");
    let mismatch = "the frame size does not match the memory";
    for (len, header) in [
        (whole - PAGE, good),
        (whole + PAGE, good),
        (whole, Some((VERSION, 64, 0))),
    ] {
        assert_eq!(refused(&memory(len, shrink, header)), mismatch);
    }
    let (_, g) = map_frames(&memory(whole, shrink, good)).expect("a tap's memory");
    assert_eq!((g.width, g.height), (64, 36));
}

#[test]
fn memory_of_another_version_names_it() {
    let whole = Geometry::new(64, 36).expect("a size").file_len();
    match map_frames(&memory(whole, SealFlags::SHRINK, Some((9, 64, 36)))) {
        Err(TapError::Version { publisher, reader }) => {
            assert_eq!((publisher, reader), (9, VERSION));
        }
        other => panic!("{other:?}"),
    }
}
