//! The capture thread offers 30 frames a second: an allocation there can take a lock another
//! thread holds. A test binary of its own, because the counting allocator is process-wide.
#![cfg(target_os = "linux")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

use frame_tap::{Offer, Publisher, SourceFrame, TapReader};

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: the system allocator, with a count beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

#[test]
fn an_offer_allocates_nothing() {
    let dir = tempfile::tempdir().expect("test directory");
    let socket = dir.path().join("frames.sock");
    let mut p = Publisher::bind(&socket, 64, 36, None).expect("bind");
    let yuyv = vec![0; 64 * 2 * 36];
    let frame = SourceFrame {
        yuyv: &yuyv,
        stride: 128,
        v4l2_sequence: 1,
        capture_mono_ns: 1,
        repeat: false,
        content_hash: 1,
    };
    let before = allocations();
    assert!(before > 0, "the counter counts");
    assert_eq!(p.offer(&frame), Offer::NoReader);
    assert_eq!(allocations(), before, "without a reader");

    let _r = TapReader::connect(&socket).expect("connect");
    let end = Instant::now() + Duration::from_secs(5);
    while !p.attached() {
        assert!(Instant::now() < end, "never attached");
        std::thread::sleep(Duration::from_millis(1));
    }
    let before = allocations();
    for n in 1..=10 {
        assert_eq!(p.offer(&frame), Offer::Published(n));
    }
    assert_eq!(allocations(), before, "with a reader");
}
