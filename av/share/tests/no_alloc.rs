//! The writer draws on every grid step: an allocation there can take a lock another thread holds.
//! A test binary of its own, because the counting allocator is process-wide.
#![cfg(target_os = "linux")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use card_share::{
    Handout, PictureInfo, PixelFormat, ShareName, ShareReader, ShareSpec, ShareWriter,
};

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: the system allocator, with a count beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

#[test]
fn a_picture_allocates_nothing() {
    let dir = tempfile::tempdir().expect("test directory");
    let name = ShareName::under(dir.path(), "a/b").expect("a name");
    let spec = ShareSpec {
        width: 64,
        height: 36,
        format: PixelFormat::Rgba,
        slots: 3,
    };
    let mut w = ShareWriter::bind(&name, &spec, Handout::default(), None).expect("bind");
    let r = ShareReader::connect(&name).expect("connect");
    let before = ALLOCATIONS.with(Cell::get);
    assert!(before > 0, "the counter counts");
    for n in 1..=10 {
        let slot = w.begin();
        let info = PictureInfo {
            grid_ns: 0,
            timeline_value: n,
        };
        assert!(matches!(w.commit(slot, info), Ok(number) if number == n));
    }
    assert_eq!(ALLOCATIONS.with(Cell::get), before);
    assert_eq!(r.offered(), 10);
}
