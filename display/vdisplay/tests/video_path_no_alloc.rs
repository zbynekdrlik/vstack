//! vstack#51: the video path allocates nothing per frame. A counting allocator counts this
//! thread's allocations while frames go through the delay line (`Shared::offer` / `take`), are
//! drawn into a held mapping and counted (`note_draw`, `presented`). The frames stand in for the
//! SDK's lent buffers (`HeldVideo` holds no heap memory of its own); they are built before the
//! count starts. The capture side is not in this test: that the input thread hands over the SDK's
//! own buffer (no 8 MB copy) rests on `run_input` taking `Shared<HeldVideo>` and av-ndi's
//! `a_held_frame_is_the_sdks_buffer_freed_once_when_dropped` (pointer equality).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::os::fd::{AsFd, FromRawFd};
use std::time::{Duration, Instant};

use av_ndi::ndi::ReceivedFrame;
use vdisplay::counters::Counters;
use vdisplay::kms::{draw_with, Mapping};
use vdisplay::pipeline::{Shared, VideoFrame};

thread_local! {
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.with(|a| a.set(a.get() + 1));
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.with(|a| a.set(a.get() + 1));
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn allocs() -> u64 {
    ALLOCS.with(Cell::get)
}

const W: usize = 1920;
const H: usize = 1080;

fn frame(tag: u8) -> ReceivedFrame {
    ReceivedFrame {
        width: W as u32,
        height: H as u32,
        fourcc: u32::from_le_bytes(*b"BGRX"),
        stride: (W * 4) as u32,
        data: vec![tag; W * 4 * H],
        timecode_100ns: 0,
    }
}

#[test]
fn frames_go_through_the_video_path_without_an_allocation() {
    let len = W * 4 * H;
    let fd = unsafe { libc::memfd_create(c"vdisplay-alloc".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.set_len(len as u64).unwrap();
    let mut out = unsafe { Mapping::new(file.as_fd(), 0, len) }.unwrap();
    let shared = Shared::<ReceivedFrame>::default();
    let counters = Counters::default();
    let mut xs = Vec::new();
    // a newest-wins run with drops: two frames offered per one taken
    let mut frames: Vec<ReceivedFrame> = (0..40).map(|i| frame(i as u8)).collect();
    let mut shown = Vec::with_capacity(frames.len());
    let before = allocs();
    while let Some(a) = frames.pop() {
        let at = Instant::now();
        shared.offer(a, at, &counters);
        if let Some(b) = frames.pop() {
            shared.offer(b, at, &counters);
        }
        let (f, at, due) = shared
            .take(Duration::from_millis(10), &counters)
            .expect("a due frame");
        let started = Instant::now();
        assert!(draw_with(f.picture(), out.bytes(), W, H, W * 4, &mut xs));
        counters.note_draw(started.elapsed());
        shared.presented(at, due, Instant::now(), &counters);
        shown.push(f);
    }
    let made = allocs() - before;
    assert_eq!(made, 0, "allocations on the video path");
    let t = counters.totals();
    assert_eq!((t.video_presented, t.video_dropped), (20, 20));
    assert_eq!(out.bytes()[0], shown.last().unwrap().data[0]);
}
