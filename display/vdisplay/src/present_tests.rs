use super::*;
use crate::pipeline::Shared;

#[test]
fn a_newer_arrival_replaces_the_waiting_one_and_counts_it_dropped() {
    let mb = Mailbox::default();
    let c = Counters::default();
    let t0 = Instant::now();
    mb.put(1u32, t0, &c);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 0);
    let t1 = t0 + Duration::from_millis(33);
    mb.put(2u32, t1, &c);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 1);
    assert_eq!(mb.take(Duration::ZERO), Some((2, t1)));
    assert_eq!(mb.take(Duration::ZERO), None);
}

#[test]
fn take_waits_for_an_arrival_until_its_timeout() {
    let mb = Arc::new(Mailbox::default());
    let c = Arc::new(Counters::default());
    let started = Instant::now();
    assert_eq!(mb.take(Duration::from_millis(30)), None::<(u32, Instant)>);
    assert!(started.elapsed() >= Duration::from_millis(30));
    let (m, cc) = (mb.clone(), c.clone());
    let at = Instant::now();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        m.put(7u32, at, &cc);
    });
    let waited = Instant::now();
    assert_eq!(mb.take(Duration::from_secs(5)), Some((7, at)));
    assert!(waited.elapsed() < Duration::from_secs(2));
    t.join().unwrap();
}

#[test]
fn a_cleared_mailbox_has_nothing() {
    let mb = Mailbox::default();
    let c = Counters::default();
    mb.put(1u32, Instant::now(), &c);
    mb.clear();
    assert_eq!(mb.take(Duration::ZERO), None);
}

#[test]
fn a_wake_ends_a_waiting_take_at_once_and_only_one() {
    let mb = Arc::new(Mailbox::<u32>::default());
    let m = mb.clone();
    let started = Instant::now();
    let t = std::thread::spawn(move || m.take(Duration::from_secs(30)));
    std::thread::sleep(Duration::from_millis(20));
    mb.wake();
    assert_eq!(t.join().unwrap(), None);
    assert!(started.elapsed() < Duration::from_secs(10));
    // seen once: the next take waits its timeout again
    mb.wake();
    assert_eq!(mb.take(Duration::ZERO), None);
    let again = Instant::now();
    assert_eq!(mb.take(Duration::from_millis(30)), None);
    assert!(again.elapsed() >= Duration::from_millis(30));
    // a frame waiting wins over a wake
    let c = Counters::default();
    let at = Instant::now();
    mb.wake();
    mb.put(5, at, &c);
    assert_eq!(mb.take(Duration::ZERO), Some((5, at)));
}

#[test]
fn drawn_buffers_count_against_the_delay_lines_byte_bound() {
    // three buffers each over half the bound, none due (the picture waits): only the newest stays
    // four made: 0 on screen, 1-3 drawn
    let pool = Pool::new(4, 6);
    for want in [1, 2, 3] {
        assert_eq!(pool.acquire(), Acquire::Free(want));
    }
    let shared = Shared::<Drawn>::default();
    shared.set_hold(Duration::from_millis(300));
    shared.hold_us.store(300_000, Ordering::Relaxed);
    let c = Counters::default();
    let big = MAX_HELD_BYTES / 2 + 1;
    for n in 1..=3 {
        shared.offer(Drawn::new(n, big, &pool), Instant::now(), &c);
    }
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 2);
    assert_eq!(pool.free_count(), 2);
}

#[test]
fn the_pool_hands_out_free_buffers_then_new_ones_up_to_its_bound() {
    // two made at open: 0 on screen, 1 free
    let pool = Pool::new(2, 4);
    assert_eq!(pool.count(), 2);
    assert_eq!(pool.free_count(), 1);
    assert_eq!(pool.acquire(), Acquire::Free(1));
    assert_eq!(pool.acquire(), Acquire::Make(2));
    // not made yet: asked again, the same index
    assert_eq!(pool.acquire(), Acquire::Make(2));
    pool.made(2);
    assert_eq!(pool.count(), 3);
    assert_eq!(pool.acquire(), Acquire::Make(3));
    pool.made(3);
    assert_eq!(pool.acquire(), Acquire::Full);
    assert_eq!(pool.max(), 4);
}

#[test]
fn a_dropped_token_gives_its_buffer_back_once() {
    let pool = Pool::new(2, 3);
    let screen = Drawn::on_screen(100, &pool);
    assert_eq!(screen.idx, 0);
    let Acquire::Free(i) = pool.acquire() else {
        panic!("buffer 1 is free")
    };
    let d = Drawn::new(i, 100, &pool);
    assert_eq!(pool.free_count(), 0);
    drop(d);
    assert_eq!(pool.free_count(), 1);
    // a second release of the same index never lists it twice
    pool.release(i);
    assert_eq!(pool.free_count(), 1);
    drop(screen);
    assert_eq!(pool.free_count(), 2);
    assert_eq!(pool.acquire(), Acquire::Free(0));
    assert_eq!(pool.acquire(), Acquire::Free(1));
}

#[test]
fn a_pool_never_bounds_below_what_it_was_made_with() {
    let pool = Pool::new(3, 1);
    assert_eq!(pool.max(), 3);
    assert_eq!(pool.free_count(), 2);
}

#[test]
fn a_token_knows_its_own_pool() {
    let (a, b) = (Pool::new(2, 3), Pool::new(2, 3));
    let d = Drawn::on_screen(1, &a);
    assert!(d.is_of(&a));
    assert!(!d.is_of(&b));
}

#[test]
fn the_pool_bound_is_the_delay_lines_plus_three() {
    // 1080p UYVY (4 MB): the frame bound (20) decides
    assert_eq!(pool_max(1920 * 2 * 1080), MAX_HELD_FRAMES + 3);
    // 4K XRGB8888 (~33 MB): the byte bound (256 MiB) decides: 8 + 3
    assert_eq!(pool_max(3840 * 4 * 2160), 8 + 3);
    assert_eq!(pool_max(MAX_HELD_BYTES / 7), 7 + 3);
    // a buffer bigger than the byte bound still holds one
    assert_eq!(pool_max(MAX_HELD_BYTES * 2), 1 + 3);
    assert_eq!(pool_max(0), MAX_HELD_FRAMES + 3);
}

#[test]
fn the_pace_is_the_wait_less_the_margin_between_the_min_and_the_max() {
    // vstack#51: no wait (the sound off) is still paced, over PACE_MIN, never one burst
    assert_eq!(PACE_MIN, Duration::from_millis(3));
    assert_eq!(pace(Duration::ZERO), PACE_MIN);
    assert_eq!(pace(PACE_MARGIN), PACE_MIN);
    assert_eq!(pace(Duration::from_millis(3)), PACE_MIN);
    assert_eq!(pace(PACE_MARGIN + PACE_MIN), PACE_MIN);
    assert_eq!(pace(Duration::from_millis(9)), Duration::from_millis(4));
    assert_eq!(pace(Duration::from_millis(10)), Duration::from_millis(5));
    assert_eq!(pace(PACE_MARGIN + PACE_MAX), PACE_MAX);
    assert_eq!(pace(Duration::from_millis(108)), PACE_MAX);
}

#[test]
fn the_strips_cover_every_row_once_in_order() {
    for h in [1usize, 2, 7, 8, 9, 720, 1080, 2160] {
        let s: Vec<_> = strips(h).collect();
        assert_eq!(s.len(), PACE_STRIPS.min(h), "{h}");
        assert_eq!(s[0].start, 0);
        assert_eq!(s.last().unwrap().end, h);
        for w in s.windows(2) {
            assert_eq!(w[0].end, w[1].start);
        }
        assert!(s.iter().all(|r| !r.is_empty()), "{h}");
    }
    let s: Vec<_> = strips(1080).collect();
    assert_eq!(s[1], 135..270);
    assert_eq!(strips(0).collect::<Vec<_>>(), vec![0..0]);
}

#[test]
fn no_pace_draws_the_whole_picture_at_once() {
    let mut calls = Vec::new();
    let mut slept = Vec::new();
    let t = draw_paced(
        1080,
        Duration::ZERO,
        |r| {
            calls.push(r);
            true
        },
        |d| slept.push(d),
    );
    assert!(t.is_some());
    assert_eq!(calls, vec![0..1080]);
    assert!(slept.is_empty());
}

/// A clock for `draw_paced_by`: a strip's copy takes `copy`, a sleep takes what it asks.
struct FakeClock {
    now: std::cell::Cell<Instant>,
}

impl FakeClock {
    fn new() -> Self {
        Self {
            now: std::cell::Cell::new(Instant::now()),
        }
    }
    fn advance(&self, d: Duration) {
        self.now.set(self.now.get() + d);
    }
}

#[test]
fn a_paced_draw_spreads_the_strips_across_the_pace() {
    let clock = FakeClock::new();
    let started = clock.now.get();
    let copy = Duration::from_micros(150);
    let pace = Duration::from_millis(8);
    let calls = std::cell::RefCell::new(Vec::new());
    let sleeps = std::cell::RefCell::new(Vec::new());
    let t = draw_paced_by(
        1080,
        pace,
        |r| {
            calls.borrow_mut().push((r, clock.now.get() - started));
            clock.advance(copy);
            true
        },
        |d| {
            sleeps.borrow_mut().push(d);
            clock.advance(d);
        },
        || clock.now.get(),
    );
    let calls = calls.into_inner();
    let ranges: Vec<_> = calls.iter().map(|(r, _)| r.clone()).collect();
    assert_eq!(ranges, strips(1080).collect::<Vec<_>>());
    // strip i starts at i/8 of the pace: a wait before each but the first fills the gap
    for (i, (_, at)) in calls.iter().enumerate() {
        assert_eq!(*at, pace * i as u32 / 8, "strip {i}");
    }
    let sleeps = sleeps.into_inner();
    assert_eq!(sleeps.len(), PACE_STRIPS - 1);
    assert!(sleeps.iter().all(|d| *d == pace / 8 - copy), "{sleeps:?}");
    // the copy time is the strips' own, the waits left out
    assert_eq!(t, Some(copy * PACE_STRIPS as u32));
}

#[test]
fn an_unpaced_draw_reports_its_copy_time() {
    let clock = FakeClock::new();
    let t = draw_paced_by(
        1080,
        Duration::ZERO,
        |_| {
            clock.advance(Duration::from_micros(900));
            true
        },
        |_| panic!("no wait"),
        || clock.now.get(),
    );
    assert_eq!(t, Some(Duration::from_micros(900)));
}

#[test]
fn a_strip_that_cannot_be_drawn_stops_the_draw() {
    let mut calls = 0;
    let t = draw_paced(
        1080,
        Duration::from_millis(2),
        |_| {
            calls += 1;
            calls < 3
        },
        |_| {},
    );
    assert_eq!(t, None);
    assert_eq!(calls, 3);
    assert_eq!(
        draw_paced(1080, Duration::ZERO, |_| false, |_| panic!("no wait")),
        None
    );
}

#[test]
fn a_draw_behind_its_pace_does_not_wait() {
    // each strip takes longer than its share of the pace: never a sleep
    let clock = FakeClock::new();
    let t = draw_paced_by(
        16,
        Duration::from_micros(80),
        |_| {
            clock.advance(Duration::from_millis(1));
            true
        },
        |_| panic!("behind the pace: no wait"),
        || clock.now.get(),
    );
    assert_eq!(t, Some(Duration::from_millis(8)));
}

#[test]
fn a_drawn_buffer_the_delay_line_drops_goes_back_to_the_pool() {
    let pool = Pool::new(2, 6);
    let shared = Shared::<Drawn>::default();
    let c = Counters::default();
    // both arrived in the past, so both are due at once
    let t0 = Instant::now() - Duration::from_millis(2);
    assert_eq!(pool.acquire(), Acquire::Free(1));
    shared.offer(Drawn::new(1, 10, &pool), t0, &c);
    assert_eq!(pool.acquire(), Acquire::Make(2));
    pool.made(2);
    shared.offer(Drawn::new(2, 10, &pool), t0 + Duration::from_millis(1), &c);
    // no wait: the older due one is dropped on the newer's offer, its buffer free
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 1);
    assert_eq!(pool.free_count(), 1);
    let (d, _, _) = shared.take(Duration::ZERO, &c).unwrap();
    assert_eq!(d.idx, 2);
    drop(d);
    assert_eq!(pool.free_count(), 2);
    assert_eq!(pool.acquire(), Acquire::Free(2));
}

/// A canvas that records each strip drawn and can refuse new buffers.
struct FakeCanvas {
    format: OutFormat,
    strips: std::cell::RefCell<Vec<(usize, Range<usize>)>>,
    made: std::cell::Cell<usize>,
    grow: std::cell::Cell<Result<(), ()>>,
    skew: usize,
}

impl FakeCanvas {
    fn new(format: OutFormat) -> Self {
        Self {
            format,
            strips: Default::default(),
            made: std::cell::Cell::new(2),
            grow: std::cell::Cell::new(Ok(())),
            skew: 0,
        }
    }
}

impl Canvas for FakeCanvas {
    fn format(&self) -> OutFormat {
        self.format
    }
    fn height(&self) -> usize {
        1080
    }
    fn buffer_bytes(&self) -> usize {
        1920 * 2 * 1080
    }
    fn add_buffer(&self) -> anyhow::Result<usize> {
        self.grow.get().map_err(|()| anyhow::anyhow!("no memory"))?;
        let n = self.made.get();
        self.made.set(n + 1);
        Ok(n + self.skew)
    }
    fn draw_rows(
        &self,
        idx: usize,
        _fourcc: u32,
        pic: Picture<'_>,
        rows: Range<usize>,
        _maps: &mut ColumnMaps,
    ) -> bool {
        self.strips.borrow_mut().push((idx, rows));
        !pic.data.is_empty()
    }
    fn read(&self, _idx: usize, _kept: &mut Vec<u8>) -> bool {
        false
    }
    fn draw_aside(
        &self,
        fourcc: u32,
        pic: Picture<'_>,
        maps: &mut ColumnMaps,
        _live: &mut Vec<u8>,
    ) -> bool {
        self.draw_rows(0, fourcc, pic, 0..0, maps)
    }
    fn mix_rows(&self, _idx: usize, _rows: Range<usize>, _fade: &Fade) -> bool {
        true
    }
}

#[test]
fn a_frame_that_cannot_be_drawn_aside_counts_as_unreadable() {
    let (out, c) = (FakeCanvas::new(OutFormat::Uyvy), Counters::default());
    let aside = |fourcc, data| {
        let frame = lent(fourcc, data).0;
        let ok = Drawer::default().aside(&out, frame, &mut vec![], &c);
        (ok, c.video_unreadable.load(Ordering::Relaxed))
    };
    assert_eq!(aside(FOURCC_UYVY, vec![1]), (Some(()), 0));
    assert_eq!(aside(FOURCC_UYVY, vec![]), (None, 1));
    assert_eq!(aside(0, vec![1]), (None, 2));
}

/// A source frame that says when it was given back (an SDK buffer).
struct Lent {
    fourcc: u32,
    data: Vec<u8>,
    back: Arc<std::sync::atomic::AtomicBool>,
}

impl VideoFrame for Lent {
    fn stamp(&self) -> i64 {
        0
    }
    fn fourcc(&self) -> u32 {
        self.fourcc
    }
    fn picture(&self) -> Picture<'_> {
        Picture {
            data: &self.data,
            width: 1920,
            height: 1080,
            stride: 3840,
        }
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        self.back.store(true, Ordering::Relaxed);
    }
}

fn lent(fourcc: u32, data: Vec<u8>) -> (Lent, Arc<std::sync::atomic::AtomicBool>) {
    let back = Arc::new(std::sync::atomic::AtomicBool::new(false));
    (
        Lent {
            fourcc,
            data,
            back: back.clone(),
        },
        back,
    )
}

fn quiet() -> Drawer {
    Drawer {
        sleep: |_| {},
        ..Drawer::default()
    }
}

#[test]
fn while_the_picture_waits_the_sdk_frame_goes_back_once_drawn() {
    // cam1: the picture waits ~100 ms for the sound; the frame must not wait with it
    let out = FakeCanvas::new(OutFormat::Uyvy);
    let pool = Pool::new(2, pool_max(out.buffer_bytes()));
    let c = Counters::default();
    let (f, back) = lent(FOURCC_UYVY, vec![1; 16]);
    let d = quiet()
        .draw(&out, &pool, f, Duration::from_millis(100), &c)
        .expect("drawn");
    assert!(back.load(Ordering::Relaxed), "the SDK frame is back");
    assert_eq!(d.idx, 1);
    assert_eq!(d.bytes, out.buffer_bytes());
    // paced: drawn in its strips, into the buffer the pool gave
    let strips_drawn = out.strips.borrow();
    assert_eq!(strips_drawn.len(), PACE_STRIPS);
    assert!(strips_drawn.iter().all(|(i, _)| *i == 1));
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 0);
}

#[test]
fn with_no_wait_the_frame_is_still_drawn_in_strips_over_the_min_pace() {
    // vstack#51: the sound off (hold 0) no longer means one burst into the write-combined buffer
    let out = FakeCanvas::new(OutFormat::Uyvy);
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let (f, back) = lent(FOURCC_UYVY, vec![1; 16]);
    // a clock of its own: a wait passes exactly the time it asks, the copy none
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    static PASSED: Mutex<Duration> = Mutex::new(Duration::ZERO);
    static WAITS: Mutex<Vec<Duration>> = Mutex::new(Vec::new());
    let mut drawer = Drawer {
        sleep: |d| {
            WAITS.lock().unwrap().push(d);
            *PASSED.lock().unwrap() += d;
        },
        now: || *BASE.get_or_init(Instant::now) + *PASSED.lock().unwrap(),
        ..Drawer::default()
    };
    assert!(drawer.draw(&out, &pool, f, Duration::ZERO, &c).is_some());
    assert!(back.load(Ordering::Relaxed));
    let want: Vec<_> = strips(1080).map(|r| (1, r)).collect();
    assert_eq!(*out.strips.borrow(), want);
    // each strip after the first starts its 1/8 of PACE_MIN after the one before
    assert_eq!(*WAITS.lock().unwrap(), vec![PACE_MIN / 8; PACE_STRIPS - 1]);
    assert_eq!(*PASSED.lock().unwrap(), PACE_MIN * 7 / 8);
}

#[test]
fn a_buffer_is_made_when_none_is_free() {
    let out = FakeCanvas::new(OutFormat::Uyvy);
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let mut drawer = quiet();
    let mut kept = Vec::new();
    for want in [1, 2, 3] {
        let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
        let d = drawer.draw(&out, &pool, f, Duration::ZERO, &c).unwrap();
        assert_eq!(d.idx, want);
        kept.push(d);
    }
    assert_eq!(pool.count(), 4);
    assert_eq!(out.made.get(), 4);
    // the bound reached (buffer 0 on screen, 1-3 held): the frame is dropped, given back
    let (f, back) = lent(FOURCC_UYVY, vec![1; 16]);
    assert!(drawer.draw(&out, &pool, f, Duration::ZERO, &c).is_none());
    assert!(back.load(Ordering::Relaxed));
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 1);
}

#[test]
fn a_buffer_that_cannot_be_made_drops_the_frame() {
    let out = FakeCanvas::new(OutFormat::Uyvy);
    out.grow.set(Err(()));
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let mut drawer = quiet();
    let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
    let first = drawer.draw(&out, &pool, f, Duration::ZERO, &c).unwrap();
    for _ in 0..2 {
        let (f, back) = lent(FOURCC_UYVY, vec![1; 16]);
        assert!(drawer.draw(&out, &pool, f, Duration::ZERO, &c).is_none());
        assert!(back.load(Ordering::Relaxed));
    }
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 2);
    assert_eq!(pool.count(), 2);
    assert!(drawer.warned_grow);
    // a free buffer again: drawn
    drop(first);
    let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
    assert!(drawer.draw(&out, &pool, f, Duration::ZERO, &c).is_some());
}

#[test]
fn a_buffer_made_at_another_index_is_not_used() {
    let mut out = FakeCanvas::new(OutFormat::Uyvy);
    out.skew = 5;
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let mut drawer = quiet();
    let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
    let _first = drawer.draw(&out, &pool, f, Duration::ZERO, &c).unwrap();
    let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
    assert!(drawer.draw(&out, &pool, f, Duration::ZERO, &c).is_none());
    assert_eq!(pool.count(), 2);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 1);
}

#[test]
fn an_undrawable_frame_is_counted_and_said_once_per_fourcc() {
    let out = FakeCanvas::new(OutFormat::Xrgb8888);
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let mut drawer = quiet();
    for _ in 0..2 {
        let (f, back) = lent(FOURCC_UYVY, vec![1; 16]);
        assert!(drawer.draw(&out, &pool, f, Duration::ZERO, &c).is_none());
        assert!(back.load(Ordering::Relaxed));
    }
    assert_eq!(c.video_unreadable.load(Ordering::Relaxed), 2);
    assert_eq!(drawer.warned_fourcc, Some(FOURCC_UYVY));
    assert!(out.strips.borrow().is_empty());
    // no buffer was taken for it
    assert_eq!(pool.free_count(), 1);
}

#[test]
fn a_frame_short_of_its_size_gives_its_buffer_back() {
    let out = FakeCanvas::new(OutFormat::Uyvy);
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let (f, back) = lent(FOURCC_UYVY, Vec::new());
    assert!(quiet()
        .draw(&out, &pool, f, Duration::from_millis(100), &c)
        .is_none());
    assert!(back.load(Ordering::Relaxed));
    assert_eq!(c.video_unreadable.load(Ordering::Relaxed), 1);
    assert_eq!(pool.free_count(), 1);
}

#[test]
fn an_alpha_frame_on_a_yuv_output_is_noted_once() {
    let out = FakeCanvas::new(OutFormat::Uyvy);
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let mut drawer = quiet();
    let (f, _) = lent(crate::draw::FOURCC_BGRA, vec![1; 16]);
    let d = drawer.draw(&out, &pool, f, Duration::ZERO, &c);
    assert!(d.is_some());
    assert!(drawer.noted_conversion);
    let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
    let mut fresh = quiet();
    assert!(fresh.draw(&out, &pool, f, Duration::ZERO, &c).is_some());
    assert!(!fresh.noted_conversion);
}

#[test]
fn the_copy_time_is_kept_on_the_drawn_buffer() {
    let out = FakeCanvas::new(OutFormat::Uyvy);
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
    let d = quiet().draw(&out, &pool, f, Duration::ZERO, &c).unwrap();
    assert!(d.draw < Duration::from_secs(1));
}

/// What `f` logs (every level), as text.
pub(crate) fn logged(f: impl FnOnce()) -> String {
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Buf::default();
    let out = buf.clone();
    let sub = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || out.clone())
        .finish();
    tracing::subscriber::with_default(sub, f);
    let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    text
}

#[test]
fn the_drawer_says_each_problem_once() {
    // a buffer that cannot be made: warned once with the error, then quiet
    let out = FakeCanvas::new(OutFormat::Uyvy);
    out.grow.set(Err(()));
    let pool = Pool::new(2, 4);
    let c = Counters::default();
    let mut drawer = quiet();
    let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
    let _kept = drawer.draw(&out, &pool, f, Duration::ZERO, &c).unwrap();
    let text = logged(|| {
        for _ in 0..3 {
            let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
            assert!(drawer.draw(&out, &pool, f, Duration::ZERO, &c).is_none());
        }
    });
    assert_eq!(
        text.matches("a buffer beyond 2: no memory").count(),
        1,
        "{text}"
    );

    // a buffer made at another index: named by it
    let mut out = FakeCanvas::new(OutFormat::Uyvy);
    out.skew = 5;
    let pool = Pool::new(2, 4);
    let mut drawer = quiet();
    let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
    let _kept = drawer.draw(&out, &pool, f, Duration::ZERO, &c).unwrap();
    let text = logged(|| {
        let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
        assert!(drawer.draw(&out, &pool, f, Duration::ZERO, &c).is_none());
    });
    assert!(text.contains("a buffer beyond 2: index 7"), "{text}");

    // an undrawable FourCC, and an alpha frame converted: each said once
    let out = FakeCanvas::new(OutFormat::Xrgb8888);
    let pool = Pool::new(2, 4);
    let mut drawer = quiet();
    let text = logged(|| {
        for _ in 0..2 {
            let (f, _) = lent(FOURCC_UYVY, vec![1; 16]);
            drawer.draw(&out, &pool, f, Duration::ZERO, &c);
        }
    });
    assert_eq!(
        text.matches("cannot be drawn on a XRGB8888 output").count(),
        1,
        "{text}"
    );
    let out = FakeCanvas::new(OutFormat::Uyvy);
    let pool = Pool::new(2, 6);
    let mut drawer = quiet();
    let text = logged(|| {
        let mut kept = Vec::new();
        for _ in 0..2 {
            let (f, _) = lent(crate::draw::FOURCC_BGRA, vec![1; 16]);
            kept.push(drawer.draw(&out, &pool, f, Duration::ZERO, &c));
        }
    });
    assert_eq!(
        text.matches("(alpha) are converted to UYVY").count(),
        1,
        "{text}"
    );
}

/// A wall's frames each have their own time: two that arrive at once both wait, a fourth
/// replaces the oldest; a screen that left the wall keeps only the newest again.
#[test]
fn a_wall_s_frames_wait_in_order_up_to_the_room() {
    let (mb, c, t) = (Mailbox::default(), Counters::default(), Instant::now());
    for n in 1..=4u32 {
        mb.put_within(WALL_ROOM, n, t, &c);
    }
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 1);
    assert_eq!(mb.take(Duration::ZERO), Some((2, t)));
    mb.put(5, t, &c);
    assert_eq!(c.video_dropped.load(Ordering::Relaxed), 3);
    assert_eq!(mb.take(Duration::ZERO), Some((5, t)));
    assert_eq!(mb.take(Duration::ZERO), None);
}
