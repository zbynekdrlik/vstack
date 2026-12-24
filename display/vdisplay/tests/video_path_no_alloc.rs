//! vstack#51: the video path allocates nothing per frame. A counting allocator counts this
//! thread's allocations while frames go the draw-on-arrival way: into the arrival `Mailbox`
//! (`put` / `take`), drawn strip by strip (`draw_paced`) into a held mapping of a buffer the
//! `Pool` hands out, the `Drawn` token through the delay line (`Shared::offer` / `take`), counted
//! (`note_draw`, `presented`) and given back when the next one is on screen. The frames stand in
//! for the SDK's lent buffers (`HeldVideo` holds no heap memory of its own); they are built before
//! the count starts. The receiver's hand-over (`deliver_video`, what `run_feed` calls) is counted
//! too, for a lone screen: the frame itself goes in its mailbox (`Frame::One`; several screens
//! share one `Arc`, vstack#67). That this frame is the SDK's own buffer (no 8 MB copy) rests on
//! av-ndi's `a_held_frame_is_the_sdks_buffer_freed_once_when_dropped` (pointer equality).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::os::fd::{AsFd, FromRawFd};
use std::time::{Duration, Instant};

use av_ndi::ndi::ReceivedFrame;
use vdisplay::counters::Counters;
use vdisplay::kms::{draw_with_rows, Mapping};
use vdisplay::pipeline::{
    assign, deliver_video, recv_options, Frame, Owner, Shared, Show, Sink, VideoFrame,
};
use vdisplay::present::{draw_paced, Acquire, Drawn, Mailbox, Pool};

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
    let shared = Shared::<Drawn>::default();
    let arrivals = Mailbox::<ReceivedFrame>::default();
    // one mapping stands in for every buffer: the pool's bookkeeping is what is counted
    let pool = Pool::new(2, 6);
    let mut on_screen = Some(Drawn::on_screen(len, &pool));
    let counters = Counters::default();
    let mut xs = Vec::new();
    // a newest-wins run with drops: two frames put per one drawn
    let mut frames: Vec<ReceivedFrame> = (0..40).map(|i| frame(i as u8)).collect();
    let mut last_tag = 0;
    let before = allocs();
    while let Some(a) = frames.pop() {
        let at = Instant::now();
        arrivals.put(a, at, &counters);
        if let Some(b) = frames.pop() {
            arrivals.put(b, at, &counters);
        }
        let (f, at) = arrivals
            .take(Duration::from_millis(10))
            .expect("an arrival");
        let idx = match pool.acquire() {
            Acquire::Free(i) => i,
            other => panic!("a buffer is free: {other:?}"),
        };
        let mut drawn = Drawn::new(idx, len, &pool);
        let copy = draw_paced(
            H,
            Duration::from_micros(200),
            |rows| draw_with_rows(f.picture(), out.bytes(), W, H, W * 4, &mut xs, rows),
            std::thread::sleep,
        );
        last_tag = f.data[0];
        drop(f);
        drawn.draw = copy.expect("drawn");
        shared.offer(drawn, at, &counters);
        let (d, at, due) = shared
            .take(Duration::from_millis(10), &counters)
            .expect("a due frame");
        counters.note_draw(d.draw);
        shared.presented(at, due, Instant::now(), &counters);
        on_screen = Some(d);
    }
    let made = allocs() - before;
    assert_eq!(made, 0, "allocations on the video path");
    let t = counters.totals();
    assert_eq!((t.video_presented, t.video_dropped), (20, 20));
    assert_eq!(out.bytes()[0], last_tag);
    drop(on_screen);
    assert_eq!(pool.free_count(), 2);
}

#[test]
fn a_receiver_hands_frames_to_a_lone_screen_without_an_allocation() {
    // vstack#67 review: the hand-over checked the screens it feeds into a list per frame
    let (_tx, config) = tokio::sync::watch::channel(vdisplay::config::ScreenConfig::default());
    let sink = Sink::<Frame<ReceivedFrame>> {
        key: "HDMI-A-1".into(),
        owner: Owner::default(),
        config,
        shared: Default::default(),
        arrivals: Default::default(),
        queue: Default::default(),
        counters: Default::default(),
    };
    assign(&sink, 1);
    let show = Show {
        source: "STRIH-SNV (program)",
        options: recv_options(&Default::default(), false, false),
        bandwidth: Default::default(),
    };
    let mut frames: Vec<ReceivedFrame> = (0..20).map(|i| frame(i as u8)).collect();
    // the first hand-over shows the source on the screen (its name is a String): not per frame
    deliver_video(1, [&sink].into_iter(), &show, frame(99), Instant::now());
    let _ = sink.arrivals.take(Duration::ZERO);
    let before = allocs();
    let mut got = 0;
    while let Some(f) = frames.pop() {
        deliver_video(1, [&sink].into_iter(), &show, f, Instant::now());
        let (one, _) = sink.arrivals.take(Duration::ZERO).expect("handed over");
        assert!(matches!(one, Frame::One(_)), "the frame itself, no Arc");
        drop(one);
        got += 1;
    }
    assert_eq!(allocs() - before, 0, "allocations in the hand-over");
    assert_eq!(got, 20);
}

#[test]
fn a_receiver_picks_its_format_without_an_allocation() {
    // vstack#67 review: the receive loop collected the screens' output kinds into a list on
    // every capture (each picture and each sound frame)
    use vdisplay::pipeline::{live_yuv, OutputKind};
    let outs = [
        (OutputKind::Yuv, false),
        (OutputKind::Yuv, false),
        (OutputKind::Rgb, true),
    ];
    let before = allocs();
    let mut yuv = 0;
    for _ in 0..100 {
        yuv += usize::from(live_yuv(false, outs.iter().copied()));
    }
    assert_eq!(allocs() - before, 0, "allocations in the format pick");
    assert_eq!(yuv, 100);
}
