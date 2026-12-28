//! Issue 1387 slice 1b: the JPEG XS sender's hand-off and its two threads (`jxs-feed`,
//! `jxs-send`); see the parent module doc. Built only with the `jxs` feature.

use super::control::BppControl;
use super::probe;
use super::sessions::{retire, run_opener, Ask, Opened, Output, Sessions};
use super::state::StateSender;
use super::{
    encoder_wedged, jxs_link, monotonic_ms, monotonic_ns, JxsFrame, JxsSocket, Offered, PacedQueue,
    SenderOptions, SliceSent, Stats, FRAMES_IN_FLIGHT, MAX_BPP, STATUS_PERIOD, WEDGE_CHECK_PERIOD,
};
use crate::jxs_link::sender_state::{signal_code, signal_of};
use crate::jxs_link::{PacketHeader, SendWindow, SlowFrame};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use svt_jpegxs_sys::{ChromaFormat, Picture};

/// The last finished status window and its sequence number (0 = none yet), published by the
/// packet thread every [`STATUS_PERIOD`] for a caller that has no log of its own to read (issue
/// 1387 slice 3: the strih OBS output reads it through `jxs/send-ffi`).
pub(super) type Published = Arc<Mutex<(u64, SendWindow)>>;

/// A converted frame on its way to the encoder.
pub(super) struct Ready {
    pub(super) pic: Picture,
    pub(super) timecode_100ns: i64,
    /// The hand-off instant: the frame is converted and queued for the encoder.
    pub(super) handed_off: Instant,
}

/// What the feeder tells the packet thread, in submit order.
pub(super) enum Job {
    /// The frames that follow belong to this (new) session, opened at `bpp`. The previous
    /// session's frames all came before it in the queue, so it is done when this arrives.
    Session { output: Output, bpp: u32 },
    /// A session at this bpp could not be opened: the current one stays (the auto bpp backs off).
    /// `penalize` = the level itself failed (a session at that bpp was refused); `false` = the
    /// frame geometry was refused, not the bpp's fault.
    Refused { bpp: u32, penalize: bool },
    /// One submitted frame: read its packets.
    Frame {
        timecode_100ns: i64,
        handed_off: Instant,
        submitted: Instant,
        /// The encoder pool's CPU and the process counters right after the submit (vstack#35).
        start: probe::Mark,
    },
}

/// The capture thread's handle. Dropping it stops and joins both sender threads.
pub struct JxsHandoff {
    /// Free pictures (the capture thread converts into one).
    pub(super) free_rx: Receiver<Picture>,
    /// Puts a picture back when the hand-off cannot take it.
    pub(super) free_tx: SyncSender<Picture>,
    ready_tx: Option<SyncSender<Ready>>,
    pub(super) stats: Arc<Stats>,
    workers: Vec<JoinHandle<()>>,
    pub(super) published: Published,
    /// The sequence of the window `take_window` last handed out.
    pub(super) taken_window: std::sync::atomic::AtomicU64,
}

// vstack#117: a session takes at most `MAX_IN_FLIGHT` pictures; a deeper pool would hit its
// "too many pictures in flight", which the feeder reads as a closed session and reopens on
// `jxs-feed` (the 50-120 ms open vstack#97 moved off it)
const _: () = assert!(super::MAX_FRAMES_IN_FLIGHT <= svt_jpegxs_sys::MAX_IN_FLIGHT);

/// A picture for this link: its bitstream holds the most any bpp the link may step to needs, so
/// a step never allocates while frames wait (vstack#97).
pub(super) fn new_picture(width: u32, height: u32, chroma: ChromaFormat) -> Picture {
    let mut pic = Picture::with_chroma(width, height, chroma);
    pic.reserve_bitstream((width as usize * height as usize * MAX_BPP as usize).div_ceil(8));
    pic
}

impl JxsHandoff {
    /// Hand one emitted frame over: the capture thread converts it straight into a free
    /// picture (no separate copy) and queues it. Never blocks: with every picture in use the
    /// frame is dropped and counted (`dropped_busy`). Allocation-free once each picture has
    /// grown to the frame size.
    pub fn offer(&self, frame: &JxsFrame<'_>) {
        let JxsFrame {
            data,
            width,
            height,
            stride,
            yuyv,
            mut timecode_100ns,
            capture_realtime_100ns,
            emit_fps,
            signal,
        } = *frame;
        self.stats
            .signal
            .store(signal_code(signal), Ordering::Relaxed);
        // the frame's own stamp: the hand-off age below is about the frame's own slot, also for
        // a fill that goes out stamped on the slot before it
        let own_timecode_100ns = timecode_100ns;
        // a frame off the 30 fps grid goes only to fill a slot the capture skipped right after a
        // taken one, stamped on that slot, like the NDI starvation repeat (issue 1387)
        let fill = if jxs_link::on_jxs_grid(timecode_100ns, emit_fps) {
            false
        } else {
            let last = self.stats.last_taken_100ns.load(Ordering::Relaxed);
            match jxs_link::jxs_fill_slot(timecode_100ns, emit_fps, last) {
                Some(hole) => {
                    timecode_100ns = hole;
                    true
                }
                None => return,
            }
        };
        // the stamp's age at the hand-off, read on the clock the timecode is stamped on (every
        // grid frame, a busy-dropped one too: the diagnostic is about the time BEFORE this point)
        self.stats.note_handoff(
            own_timecode_100ns,
            capture_realtime_100ns,
            crate::jxs_recv::realtime_100ns(),
        );
        if !yuyv {
            self.stats.not_yuyv.store(true, Ordering::Relaxed);
            return;
        }
        let Ok(mut pic) = self.free_rx.try_recv() else {
            self.stats.note_dropped();
            return;
        };
        let started = Instant::now();
        if pic.planes().width() != width || pic.planes().height() != height {
            pic = new_picture(width, height, ChromaFormat::Yuv422);
        }
        let ok = {
            let (y, u, v) = pic.planes_mut().planes_mut();
            jxs_link::yuyv_to_planar422(
                data,
                stride as usize,
                width as usize,
                height as usize,
                y,
                u,
                v,
            )
        };
        let handed_off = Instant::now();
        self.stats
            .note_convert(handed_off.duration_since(started).as_nanos() as u64);
        if !ok {
            self.stats.convert_errors.fetch_add(1, Ordering::Relaxed);
            let _ = self.free_tx.try_send(pic);
            return;
        }
        if self.queue(Ready {
            pic,
            timecode_100ns,
            handed_off,
        }) == Offered::Taken
        {
            self.stats
                .last_taken_100ns
                .store(timecode_100ns, Ordering::Relaxed);
            if fill {
                self.stats.slot_fills.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Queue a converted picture for the feeder (never blocks).
    pub(super) fn queue(&self, ready: Ready) -> Offered {
        let Some(tx) = &self.ready_tx else {
            let _ = self.free_tx.try_send(ready.pic);
            return Offered::Busy;
        };
        match tx.try_send(ready) {
            Ok(()) => Offered::Taken,
            // the queue holds every picture there is, so it is never full; with the feeder gone
            // (its thread ended) the picture goes back to the pool and the frame is a drop
            Err(TrySendError::Full(r)) | Err(TrySendError::Disconnected(r)) => {
                self.stats.note_dropped();
                let _ = self.free_tx.try_send(r.pic);
                Offered::Busy
            }
        }
    }

    /// Frames dropped because every picture was in use, since the last status line.
    pub fn dropped_busy(&self) -> u64 {
        self.stats.dropped_busy.load(Ordering::Relaxed)
    }

    /// Test only: take pictures out of the pool until `free` remain, and hand them to the caller
    /// to keep alive. The tests of what happens when every picture is busy run on a pool of two,
    /// whatever the link's pool is.
    #[cfg(test)]
    pub(super) fn hold_spare(&self, free: usize) -> Vec<Picture> {
        (free..self.stats.pool.0)
            .map(|_| self.free_rx.try_recv().expect("a free picture"))
            .collect()
    }

    /// A hand-off with the default pool of [`FRAMES_IN_FLIGHT`] pictures and no threads yet.
    #[cfg(test)]
    pub(super) fn unstarted() -> (Self, Receiver<Ready>) {
        Self::unstarted_with(FRAMES_IN_FLIGHT)
    }

    /// A hand-off with its pool of `frames` pictures and no threads yet: offers fill the
    /// pictures into the returned ready queue, nobody drains it until [`Self::start_threads`].
    /// The ready queue holds the whole pool, so a taken picture always finds room there.
    pub(super) fn unstarted_with(frames: usize) -> (Self, Receiver<Ready>) {
        let (free_tx, free_rx) = mpsc::sync_channel(frames);
        for _ in 0..frames {
            free_tx.try_send(Picture::new(0, 0)).expect("room");
        }
        let (ready_tx, ready_rx) = mpsc::sync_channel(frames);
        (
            Self {
                free_rx,
                free_tx,
                ready_tx: Some(ready_tx),
                stats: Arc::new(Stats {
                    pool: super::Pool(frames),
                    ..Stats::default()
                }),
                workers: Vec::new(),
                published: Arc::new(Mutex::new((0, SendWindow::default()))),
                taken_window: std::sync::atomic::AtomicU64::new(0),
            },
            ready_rx,
        )
    }

    /// Give every free picture the size of the frames to come (vstack#126): ~7 MB each, locked in
    /// memory as they are allocated, which the capture thread must not wait for in a running show.
    fn size_pictures(&self, width: u32, height: u32) {
        for _ in 0..self.stats.pool.0 {
            if self.free_rx.try_recv().is_ok() {
                let pic = new_picture(width, height, ChromaFormat::Yuv422);
                let _ = self.free_tx.try_send(pic);
            }
        }
    }

    /// Start `jxs-feed` on `ready_rx` and `jxs-send`; `false` (logged) when a thread could
    /// not be spawned.
    pub(super) fn start_threads(
        &mut self,
        ready_rx: Receiver<Ready>,
        socket: JxsSocket,
        camera_id: u8,
        cores: Vec<usize>,
        opts: SenderOptions,
    ) -> bool {
        // a session change + every frame in flight, with room to spare
        let (job_tx, job_rx) = mpsc::sync_channel::<Job>(FRAMES_IN_FLIGHT * 4);
        // the bpp the encoder should run: written by the packet thread's auto bpp, read by the
        // feeder between frames
        let want = Arc::new(AtomicU32::new(opts.bpp.start()));
        // vstack#97: the session opens and closes, off the two threads the frames go through
        let (ask_tx, ask_rx) = mpsc::channel::<Ask>();
        let (opened_tx, opened_rx) = mpsc::channel::<Opened>();
        let open_cores = cores.clone();
        let opener = std::thread::Builder::new()
            .name("jxs-open".into())
            .spawn(move || run_opener(ask_rx, opened_tx, open_cores, opts));
        match opener {
            Ok(h) => self.workers.push(h),
            Err(e) => {
                tracing::error!("jxs send: thread spawn failed: {e} (issue 1387)");
                return false;
            }
        }
        let sessions = Sessions::new(cores.clone(), opts, ask_tx.clone(), opened_rx);
        let (feed_stats, feed_free, feed_want) = (
            Arc::clone(&self.stats),
            self.free_tx.clone(),
            Arc::clone(&want),
        );
        let feeder = std::thread::Builder::new()
            .name("jxs-feed".into())
            .spawn(move || {
                feed(
                    ready_rx, job_tx, feed_free, feed_stats, sessions, feed_want, opts.fifo,
                )
            });
        match feeder {
            Ok(h) => self.workers.push(h),
            Err(e) => {
                tracing::error!("jxs send: thread spawn failed: {e} (issue 1387)");
                return false;
            }
        }
        let (send_stats, send_free) = (Arc::clone(&self.stats), self.free_tx.clone());
        let published = Arc::clone(&self.published);
        let sender = std::thread::Builder::new()
            .name("jxs-send".into())
            .spawn(move || {
                send(
                    job_rx, socket, camera_id, send_free, send_stats, cores, opts, want, published,
                    ask_tx,
                )
            });
        match sender {
            Ok(h) => {
                self.workers.push(h);
                true
            }
            Err(e) => {
                tracing::error!("jxs send: thread spawn failed: {e} (issue 1387)");
                false
            }
        }
    }
}

/// How long closing the hand-off waits for its threads (a wedged library call never returns; the
/// capture loop's shutdown must not hang on it).
const JOIN_BOUND: Duration = Duration::from_secs(2);

impl JxsHandoff {
    /// Close the link; its threads that still run after [`JOIN_BOUND`] (vstack#134: they and
    /// their socket are not gone yet).
    pub fn close(mut self) -> Vec<JoinHandle<()>> {
        self.stop()
    }

    fn stop(&mut self) -> Vec<JoinHandle<()>> {
        // closing the ready queue ends the feeder, which closes the job queue and ends the
        // packet thread after the frames it still holds
        self.ready_tx = None;
        let deadline = Instant::now() + JOIN_BOUND;
        let mut left = Vec::new();
        for w in self.workers.drain(..) {
            while !w.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if w.is_finished() {
                let _ = w.join();
            } else {
                tracing::warn!(
                    "jxs send: thread {:?} still runs after {JOIN_BOUND:?} (issue 1387)",
                    w.thread().name()
                );
                left.push(w);
            }
        }
        left
    }
}

impl Drop for JxsHandoff {
    fn drop(&mut self) {
        // what still runs is left detached
        self.stop();
    }
}

pub(super) fn spawn(
    socket: JxsSocket,
    camera_id: u8,
    cores: Vec<usize>,
    opts: SenderOptions,
) -> Option<JxsHandoff> {
    let (mut h, ready_rx) = JxsHandoff::unstarted_with(opts.frames_in_flight);
    if let Some((width, height)) = opts.picture {
        h.size_pictures(width, height);
    }
    // a failed start drops `h`: the closed ready queue ends a feeder already started
    h.start_threads(ready_rx, socket, camera_id, cores, opts)
        .then_some(h)
}

/// The link's SCHED_FIFO ([`SenderOptions::fifo`]) for the calling sender thread. Both sender
/// threads take it: an encoder at FIFO beside a SCHED_OTHER packet thread on the same cores would
/// delay the slices of the frame before it. `inherited`: only the feeder, whose session open
/// creates the library threads, passes FIFO on to its children; `jxs-send` uses reset-on-fork.
pub(super) fn raise_fifo(label: &str, fifo: Option<i32>, inherited: bool) {
    let Some(prio) = fifo else { return };
    let ok = if inherited {
        crate::affinity::set_current_thread_fifo_inherited(prio)
    } else {
        crate::affinity::set_current_thread_fifo_reset_on_fork(prio)
    };
    if ok {
        tracing::info!(
            "jxs send: {label} SCHED_FIFO {prio} (below the capture's {}) (issue 1387)",
            crate::affinity::CAPTURE_FIFO_PRIORITY
        );
    } else {
        tracing::warn!(
            "jxs send: {label}: SCHED_FIFO {prio} refused (needs CAP_SYS_NICE) -- SCHED_OTHER (issue 1387)"
        );
    }
}

/// vstack#45: the opt-in nice (0 = unchanged) for the calling sender thread; a refusal is a WARN.
fn set_nice(label: &str, nice: i32) {
    if nice == 0 {
        return;
    }
    match crate::affinity::set_current_thread_nice(nice) {
        Ok(()) => tracing::info!("jxs send: {label} nice {nice} (vstack#45)"),
        Err(e) => tracing::warn!("jxs send: {label}: nice {nice} not set: {e} (vstack#45)"),
    }
}

/// vstack#45: what the packet thread does with its opt-in EEVDF slice.
#[derive(Debug, PartialEq)]
enum SlicePlan {
    /// No slice asked for: the kernel's own.
    Off,
    /// A slice asked for, but the thread got its FIFO priority: a FIFO thread has no EEVDF
    /// slice. (A refused FIFO leaves it SCHED_OTHER, and the slice is the fallback.)
    SkipFifo(u32),
    /// Set this slice, in us.
    Set(u32),
}

fn slice_plan(us: u32, fifo: bool) -> SlicePlan {
    match (us, fifo) {
        (0, _) => SlicePlan::Off,
        (us, true) => SlicePlan::SkipFifo(us),
        (us, false) => SlicePlan::Set(us),
    }
}

fn shorten_slice(label: &str, plan: SlicePlan) {
    match plan {
        SlicePlan::Off => {}
        SlicePlan::SkipFifo(us) => tracing::info!(
            "jxs send: {label} EEVDF slice {us} us skipped: the thread runs SCHED_FIFO (vstack#45)"
        ),
        SlicePlan::Set(us) => {
            match crate::affinity::set_current_thread_slice_ns(us as u64 * 1000) {
                Ok(()) => tracing::info!("jxs send: {label} EEVDF slice {us} us (vstack#45)"),
                Err(e) => {
                    tracing::warn!(
                        "jxs send: {label}: EEVDF slice {us} us not set: {e} (vstack#45)"
                    )
                }
            }
        }
    }
}

pub(super) fn pin(label: &str, cores: &[usize]) {
    #[cfg(target_os = "linux")]
    if !crate::affinity::pin_current_thread_to(cores) {
        tracing::warn!("jxs send: {label} could not be pinned to {cores:?} (issue 1387)");
    }
}

/// What [`WedgeAlarm::step`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WedgeEvent {
    /// A frame in flight and no packet for `since` ms.
    Raised { in_flight: usize, since: u64 },
    /// Packets flow again (the progress stamp moved past the one seen at the alarm).
    Recovered,
    /// Nothing in flight any more, with no packet since the alarm (an abandoned session).
    Cleared,
}

/// The feeder's watch on the packet thread: one CRITICAL line when a frame has been in flight
/// with no packet for [`super::WEDGE_MS`], one line when that ends.
#[derive(Debug, Default)]
struct WedgeAlarm {
    raised: bool,
    progress_at_raise: u64,
}

impl WedgeAlarm {
    /// The pure transition at `now_ms` (the [`monotonic_ms`] clock).
    fn step(&mut self, stats: &Stats, now_ms: u64) -> Option<WedgeEvent> {
        let in_flight = stats.in_flight.load(Ordering::Relaxed);
        let progress = stats.progress_ms.load(Ordering::Relaxed);
        let since = now_ms.saturating_sub(progress);
        let wedged = encoder_wedged(in_flight, since);
        let event = match (self.raised, wedged) {
            (false, true) => {
                self.progress_at_raise = progress;
                Some(WedgeEvent::Raised { in_flight, since })
            }
            (true, false) if progress > self.progress_at_raise => Some(WedgeEvent::Recovered),
            (true, false) => Some(WedgeEvent::Cleared),
            _ => None,
        };
        self.raised = wedged;
        event
    }

    fn check(&mut self, stats: &Stats) {
        match self.step(stats, monotonic_ms()) {
            Some(WedgeEvent::Raised { in_flight, since }) => tracing::error!(
                "CRITICAL jxs send: encoder wedged -- {in_flight} frame(s) in flight, no packet for {since} ms; every new frame is dropped_busy ({} since the last status line) (issue 1387)",
                stats.dropped_busy.load(Ordering::Relaxed)
            ),
            Some(WedgeEvent::Recovered) => {
                tracing::warn!("jxs send: the encoder delivers packets again (issue 1387)")
            }
            Some(WedgeEvent::Cleared) => tracing::warn!(
                "jxs send: encoder wedge cleared, nothing in flight any more (issue 1387)"
            ),
            None => {}
        }
    }
}

/// `jxs-feed`: opens the link's first encoder (its threads inherit this thread's cores, and its
/// SCHED_FIFO when `fifo` is set) and hands every converted picture to it the moment it is
/// ready, so the next frame starts while the previous one's slices still go out. Between frames
/// it asks for a session at the bpp the packet thread's auto bpp wants ([`Sessions`], opened on
/// `jxs-open`) and watches the packet thread ([`WedgeAlarm`]).
fn feed(
    ready_rx: Receiver<Ready>,
    job_tx: SyncSender<Job>,
    free_tx: SyncSender<Picture>,
    stats: Arc<Stats>,
    mut s: Sessions,
    want: Arc<AtomicU32>,
    fifo: Option<i32>,
) {
    pin("jxs-feed", s.cores());
    // inherited by the library's worker threads (created inside the session open), the one
    // deliberate exception to the reset-on-fork rule (affinity.rs)
    raise_fifo("jxs-feed and the encoder threads", fifo, true);
    let mut warned_submit = false;
    let mut alarm = WedgeAlarm::default();
    loop {
        let r = match ready_rx.recv_timeout(WEDGE_CHECK_PERIOD) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                alarm.check(&stats);
                if s.prepare(want.load(Ordering::Relaxed), &job_tx).is_err() {
                    return;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        alarm.check(&stats);
        let p = r.pic.planes();
        let g = (p.width(), p.height(), p.chroma());
        let mut pic = r.pic;
        // two tries: a session the packet thread abandoned after a codec error re-opens once
        // and takes this same picture
        for attempt in 0..2 {
            match s.ensure(g, want.load(Ordering::Relaxed), &job_tx) {
                Ok(true) => {}
                Ok(false) => {
                    stats.convert_errors.fetch_add(1, Ordering::Relaxed);
                    let _ = free_tx.try_send(pic);
                    break;
                }
                Err(()) => return,
            }
            let i = s.input().expect("ensured above");
            let submitted = Instant::now();
            match i.submit(pic) {
                Ok(()) => {
                    // a few µs before the job reaches the packet thread; that thread then waits
                    // milliseconds for the first coded packet, so no slice leaves later
                    let start = probe::Mark::take(|| i.pool_cpu_ns());
                    let now = stats.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
                    stats.in_flight_max.fetch_max(now, Ordering::Relaxed);
                    let job = Job::Frame {
                        timecode_100ns: r.timecode_100ns,
                        handed_off: r.handed_off,
                        submitted,
                        start,
                    };
                    if job_tx.send(job).is_err() {
                        return;
                    }
                    break;
                }
                Err((back, e)) => {
                    s.replace_input(None);
                    if e.is_session_state() && attempt == 0 {
                        // closed by the packet thread: re-open, same picture
                        pic = back;
                        continue;
                    }
                    stats.convert_errors.fetch_add(1, Ordering::Relaxed);
                    let _ = free_tx.try_send(back);
                    if !warned_submit {
                        tracing::error!("jxs send: {e} -- re-opening the encoder (issue 1387)");
                        warned_submit = true;
                    }
                    break;
                }
            }
        }
        // between frames: a newly wanted bpp is asked of `jxs-open`, and what it opened is
        // swapped in at the next frame
        if s.prepare(want.load(Ordering::Relaxed), &job_tx).is_err() {
            return;
        }
    }
}

/// `jxs-send`: reads each submitted frame's packets as the encoder produces them and puts
/// every slice on the wire at once (paced: the slices due now, the rest queued); gives the
/// picture back after the last packet read, then sends a paced frame's queued rest on the
/// schedule (vstack#27); reads the
/// receiver's reports and runs the auto bpp ([`BppControl`]); logs the status line every
/// [`STATUS_PERIOD`].
#[allow(clippy::too_many_arguments)]
fn send(
    job_rx: Receiver<Job>,
    mut socket: JxsSocket,
    camera_id: u8,
    free_tx: SyncSender<Picture>,
    stats: Arc<Stats>,
    cores: Vec<usize>,
    opts: SenderOptions,
    want: Arc<AtomicU32>,
    published: Published,
    asks: Sender<Ask>,
) {
    pin("jxs-send", &cores);
    raise_fifo("jxs-send", opts.fifo, false);
    // the policy the thread really has: a refused FIFO leaves it SCHED_OTHER, on the slice
    let fifo = crate::affinity::thread_policy(0).is_some_and(|(p, _)| p == libc::SCHED_FIFO as u32);
    set_nice("jxs-send", opts.send_nice);
    shorten_slice("jxs-send", slice_plan(opts.send_slice_us, fifo));
    let mut output: Option<Output> = None;
    let mut window = SendWindow::default();
    let mut bpp = BppControl::new(opts, want, socket.local_iface());
    let mut last_status = Instant::now();
    let mut datagrams: Vec<u8> = Vec::with_capacity(70_000);
    // the FEC parity of each slice (issue 1387 item 3), sent right after it
    let mut parity: Vec<u8> = Vec::with_capacity(8 * jxs_link::DATAGRAM_MAX_LEN);
    // vstack#58: the datagram size, 1472 until a jumbo probe passes (only when permitted)
    let mut link_size = super::jumbo::LinkSize::new(opts.datagram, &socket);
    let mut warned_format = false;
    let mut warned_encode = false;
    // the send pacing (issue 1387): this thread waits for each send's departure time, never the
    // encoder (its packets are already coded into the frame's own bitstream) nor the caller. The
    // rate is decided per frame from the receiver's link (`PaceControl`), a change takes effect
    // at the next frame boundary.
    let mut pace: Option<jxs_link::pace::PaceSchedule> = None;
    // this sender's own first-send delay is read on the wall clock minus its steps, like the
    // receiver's arrivals (the congestion control's delay signal, issue 1387 item 2)
    let wall_steps = jxs_link::congestion_meter::WallSteps::default();
    let mut slack_tightened = false;
    // a paced frame's sends not yet on the wire (vstack#27), reused frame after frame
    let mut queue = PacedQueue::new(socket.datagram());
    // vstack#38: the resends of a link that opted in (off: nothing of it runs)
    let mut resender = (opts.resend_frames > 0).then(|| {
        super::resend::Resender::with_cap(
            opts.resend_frames as usize,
            opts.resend_cap,
            socket.datagram(),
        )
    });
    // off: today's 100 ms wait for a job; on: a request is served within ~1 ms between frames
    let job_wait = Duration::from_millis(if resender.is_some() { 1 } else { 100 });
    // vstack#37: what the pace did this window, across pace changes (`None` = never paced)
    let mut pace_stats: Option<jxs_link::pace::PaceStats> = None;
    // when this thread was last done with a frame (vstack#97: a frame submitted before that
    // waited for this thread, or behind the frame before it, not for its own encode)
    let mut free_since = Instant::now();
    // vstack#185: how many pictures left, said behind each one to a receiver that asks for it
    let mut state = StateSender::default();
    loop {
        if last_status.elapsed() >= STATUS_PERIOD {
            stats.drain_into(&mut window);
            window.window_s = last_status.elapsed().as_secs_f64();
            bpp.fill(&mut window);
            window.jumbo = link_size.window();
            if let Some(r) = resender.as_mut() {
                window.resend = Some(std::mem::take(&mut r.counts).into());
            }
            if let Some(p) = pace.as_mut() {
                pace_stats.get_or_insert_default().merge(p.take_stats());
            }
            window.pace_stats = pace_stats.take();
            if stats.not_yuyv.load(Ordering::Relaxed) && !warned_format {
                tracing::warn!(
                    "jxs send: the capture is not YUYV -- frames are not sent (issue 1387)"
                );
                warned_format = true;
            }
            tracing::info!("{}", window.status_line());
            {
                let mut p = published.lock().unwrap_or_else(|e| e.into_inner());
                *p = (p.0 + 1, window);
            }
            window = SendWindow::default();
            last_status = Instant::now();
        }
        stats.progress_ms.store(monotonic_ms(), Ordering::Relaxed);
        let report = match resender.as_mut() {
            Some(r) => {
                // the loop's turn already counts as progress (the wedge alarm)
                r.service(&socket, camera_id, pace.as_mut(), true);
                r.take_report()
            }
            None => socket.take_report(camera_id),
        };
        link_size.poll(
            &socket,
            camera_id,
            report.as_ref(),
            pace.as_mut(),
            monotonic_ns(),
        );
        if let Some(r) = report.as_ref() {
            state.on_report(r, monotonic_ms());
        }
        bpp.poll_report(report, &stats);
        let job = match job_rx.recv_timeout(job_wait) {
            Ok(j) => j,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let (timecode, handed_off, submitted, start) = match job {
            Job::Session { output: o, bpp: b } => {
                // every frame of the previous session came before this job: it is done, and
                // `jxs-open` closes it (that can take tens of ms, vstack#97)
                if let Some(old) = output.replace(o) {
                    retire(&asks, Ask::CloseOutput(old));
                }
                bpp.on_session(b);
                continue;
            }
            Job::Refused { bpp: b, penalize } => {
                bpp.on_refused(b, penalize);
                continue;
            }
            Job::Frame {
                timecode_100ns,
                handed_off,
                submitted,
                start,
            } => (timecode_100ns, handed_off, submitted, start),
        };
        // vstack#121: how long the frame waited in this sender's own queue (its submit to now)
        let queued = Instant::now().saturating_duration_since(submitted);
        // this thread's own counters from taking the frame (vstack#35)
        let (send_start, send_start_ns) = probe::thread_mark();
        let Some(out) = output.as_ref() else {
            stats.in_flight.fetch_sub(1, Ordering::Relaxed);
            continue;
        };
        bpp.on_frame(timecode);
        // vstack#58: a size switch takes effect here, between frames (nothing of the last frame
        // is queued any more: its paced rest left before its picture was handed back)
        let size = link_size.frame(timecode.max(0) as u64);
        if size != socket.datagram() {
            socket.set_datagram(size);
            queue.set_size(size);
            bpp.pace.set_datagram(size);
            if let Some(r) = resender.as_mut() {
                r.set_size(size);
            }
        }
        bpp.pace
            .on_frames(out.width(), out.height(), bpp.session_bpp());
        if let Some(d) = bpp.pace.on_frame_taken(
            timecode.max(0) as u64,
            (queued.as_nanos() / 100).min(i64::MAX as u128) as i64,
        ) {
            if let Some(p) = pace.as_mut() {
                pace_stats.get_or_insert_default().merge(p.take_stats());
            }
            pace = jxs_link::pace::PaceSchedule::new(d.mbps);
            if pace.is_some() && !std::mem::replace(&mut slack_tightened, true) {
                super::tighten_timer_slack();
            }
        }
        let count = jxs_link::packets_per_frame(out.height());
        // the packets that fit the wire format and went out
        let mut slices = 0u64;
        let mut bytes = 0u64;
        // the frame's sends, summed (vstack#27: in the callback and after it)
        let mut frame = SliceSent::default();
        let mut last_sent: Option<Instant> = None;
        let mut codec = jxs_link::pace::CodecClock::default();
        let codec_from = submitted.max(free_since);
        let codec_ns = |t: Instant| t.saturating_duration_since(codec_from).as_nanos() as u64;
        queue.clear();
        // paced: the encoder is polled, never waited on, and the sends due go out between its
        // packets, so the schedule holds while it codes; the picture is freed when the frame is
        // coded and the rest leaves on the schedule after (vstack#27). Line rate: every slice
        // goes out at once from a blocking read, as before.
        let paced = pace.is_some();
        let mut on_event = |p: Option<(u32, &[u8], bool)>| {
            let Some((index, packet, _last)) = p else {
                // no packet out yet: the encoder's time ends here at the latest, the sends and the
                // sleep after this look are this thread's own
                codec.empty_poll(codec_ns(Instant::now()));
                if let Some(r) = resender.as_mut() {
                    // a resend is no send of this frame: its first send and wire time stay the
                    // frame's own (the delay signal reads them)
                    r.service(&socket, camera_id, pace.as_mut(), false);
                }
                if let Some(p) = pace.as_mut() {
                    frame.add(socket.send_due(&mut queue, p, monotonic_ns()));
                }
                super::sleep_until_monotonic_ns(queue.next_look_ns(pace.as_ref(), monotonic_ns()));
                return;
            };
            codec.enter(codec_ns(Instant::now()));
            stats.progress_ms.store(monotonic_ms(), Ordering::Relaxed);
            if let Some(r) = resender.as_mut() {
                // a resend is no send of this frame: its first send and wire time stay the
                // frame's own (the delay signal reads them)
                r.service(&socket, camera_id, pace.as_mut(), false);
            }
            let Some((slice_index, slice_count)) = jxs_link::wire_place(index, count) else {
                codec.exit(codec_ns(Instant::now()));
                return;
            };
            let base = PacketHeader {
                camera_id,
                timecode_100ns: timecode.max(0) as u64,
                slice_index,
                slice_count,
                offset: 0,
                slice_len: 0,
            };
            match jxs_link::build_slice_datagrams_sized(size, base, packet, &mut datagrams) {
                Ok(_) => {
                    if let Some(r) = resender.as_mut() {
                        r.record(
                            base.timecode_100ns,
                            index as usize,
                            count as usize,
                            &datagrams,
                        );
                    }
                    frame.add(send_now(&socket, &mut queue, &mut pace, &datagrams));
                    let groups = jxs_link::fec::build_parity_sized(size, &datagrams, &mut parity);
                    frame.add(send_now(&socket, &mut queue, &mut pace, &parity));
                    window.fec_sent += groups as u64;
                    last_sent = Some(Instant::now());
                    slices += 1;
                    bytes += packet.len() as u64;
                }
                // not in `slices`: the frame is not whole, which is counted and logged below
                Err(e) => tracing::debug!("jxs send: packet {index} is not sendable: {e:?}"),
            }
            codec.exit(codec_ns(Instant::now()));
        };
        let result = if paced {
            out.recv_frame_polled(&mut on_event)
        } else {
            out.recv_frame(|index, packet, last| on_event(Some((index, packet, last))))
        };
        // in flight from its submit to its last packet read (or its failure)
        stats.in_flight.fetch_sub(1, Ordering::Relaxed);
        match result {
            Ok((pic, n)) => {
                let coded = Instant::now();
                let _ = free_tx.try_send(pic);
                // the frame is coded: the pool's CPU and the counters end here (vstack#35), read
                // after the picture is back so they never delay it
                let end = probe::Mark::take(|| out.pool_cpu_ns());
                let (send_end, send_end_ns) = probe::thread_mark();
                // the paced rest of the frame, its picture already back in the pool (vstack#27)
                if let Some(p) = pace.as_mut() {
                    let rest = match resender.as_mut() {
                        Some(r) => socket.send_queued_paced_with(&mut queue, p, |p| {
                            r.service(&socket, camera_id, Some(p), false);
                            SliceSent::default()
                        }),
                        None => socket.send_queued_paced(&mut queue, p),
                    };
                    if rest.first.is_some() {
                        last_sent = Some(Instant::now());
                    }
                    frame.add(rest);
                    stats.progress_ms.store(monotonic_ms(), Ordering::Relaxed);
                }
                let (first_sent, paced_ns) = (frame.first, frame.paced_ns);
                // the first send's wall time, read back from its own instant: a paced frame's
                // first send may come only in the queued rest (review)
                let first_wall =
                    first_sent.map(|t| first_send_wall(wall_steps.steps_100ns(), t.elapsed()));
                if (n, slices) == (count, u64::from(count)) {
                    let first = first_sent
                        .map(|t| t.duration_since(handed_off).as_secs_f64() * 1000.0)
                        .unwrap_or(0.0);
                    // the frame's own time, without the end readings of vstack#35
                    let encode_ms = submitted
                        .elapsed()
                        .saturating_sub(Duration::from_nanos(probe::cost_ns([
                            end.cost_ns,
                            send_end_ns,
                            0,
                            0,
                        ])))
                        .as_secs_f64()
                        * 1000.0;
                    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
                    window.note_frame_split(
                        slices,
                        bytes,
                        first,
                        SlowFrame {
                            encode_ms,
                            wait_ms: ms(submitted.saturating_duration_since(handed_off)),
                            coded_ms: ms(coded.saturating_duration_since(submitted)),
                            enc_cpu_ms: end.pool_cpu_ms_since(&start),
                            send: probe::thread_since(send_start, send_end),
                            whole_process: end.process_since(&start),
                        },
                    );
                    window.note_probe(probe::cost_ns([
                        start.cost_ns,
                        send_start_ns,
                        end.cost_ns,
                        send_end_ns,
                    ]));
                    window.enc_threads = out.pool_threads();
                    if let (Some(a), Some(b)) = (first_sent, last_sent) {
                        let wire_ms = b.saturating_duration_since(a).as_secs_f64() * 1000.0;
                        window.note_wire(wire_ms);
                        bpp.pace.on_wire(wire_ms, frame.paced_span_bytes());
                    }
                    if let Some((w, steps)) = first_wall {
                        bpp.pace.on_first_send(timecode.max(0) as u64, w, steps);
                    }
                    // the auto bpp judges the codec, not the wire: the time to the first packet
                    // plus the waits for the encoder (live 31.10.2026); a link too slow for the
                    // frames shows as dropped_busy, which steps it down on its own
                    bpp.on_frame_sent(
                        codec
                            .codec_ms()
                            .unwrap_or_else(|| jxs_link::pace::codec_ms(encode_ms, paced_ns)),
                    );
                } else {
                    window.encode_errors += 1;
                    bpp.on_frame_error();
                    if !warned_encode {
                        tracing::error!(
                            "jxs send: the encoder made {n} packets, the wire format expects {count} (issue 1387)"
                        );
                        warned_encode = true;
                    }
                }
            }
            // a frame of a session already abandoned: its picture came back with it
            Err(e) if e.is_session_state() => {}
            Err(e) => {
                window.encode_errors += 1;
                bpp.on_frame_error();
                if !warned_encode {
                    tracing::error!("jxs send: {e} -- re-opening the encoder (issue 1387)");
                    warned_encode = true;
                }
                for pic in out.abandon() {
                    let _ = free_tx.try_send(pic);
                }
            }
        }
        // the whole frame is on the wire: a frame the encoder gave nothing of is left out
        if frame.first.is_some() {
            let signal = signal_of(stats.signal.load(Ordering::Relaxed));
            let timecode = timecode.max(0) as u64;
            if let Some(s) = state.picture_sent(camera_id, timecode, signal, monotonic_ms()) {
                frame.add(socket.send_slice_paced(&s, None));
            }
        }
        free_since = Instant::now();
        let errors = frame.errors;
        window.send_errors += errors + socket.take_read_errors();
    }
}

/// One slice buffer's sends: paced, queued and only the due ones sent now (vstack#27); line
/// rate, all at once.
fn send_now(
    socket: &JxsSocket,
    queue: &mut PacedQueue,
    pace: &mut Option<jxs_link::pace::PaceSchedule>,
    buf: &[u8],
) -> SliceSent {
    match pace {
        Some(p) => {
            queue.push(buf);
            socket.send_due(queue, p, monotonic_ns())
        }
        None => socket.send_slice_paced(buf, None),
    }
}

/// The wall clock of a send `ago` before now, minus the wall clock's steps, and the steps
/// (`jxs_link::congestion_meter`: the pace control's delay signal).
fn first_send_wall(steps_100ns: i64, ago: Duration) -> (i64, i64) {
    let ago_100ns = (ago.as_nanos() / 100) as i64;
    (
        crate::jxs_recv::realtime_100ns() - ago_100ns - steps_100ns,
        steps_100ns,
    )
}

#[cfg(test)]
mod slice_plan_tests {
    use super::{slice_plan, SlicePlan};

    /// vstack#45: no slice asked = none; beside FIFO it is skipped (a FIFO thread has none).
    #[test]
    fn the_packet_thread_sets_a_slice_only_when_asked_and_not_fifo() {
        assert_eq!(slice_plan(0, false), SlicePlan::Off);
        assert_eq!(slice_plan(0, true), SlicePlan::Off);
        assert_eq!(slice_plan(300, false), SlicePlan::Set(300));
        assert_eq!(slice_plan(300, true), SlicePlan::SkipFifo(300));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A send 30 ms ago on a wall clock stepped forward by one second reads 1.03 s before now:
    /// the step never reads as delay, and a paced frame's first send keeps its own time
    /// (vstack#27 review).
    #[test]
    fn a_first_sends_wall_time_is_its_own_minus_the_wall_clocks_steps() {
        let before = crate::jxs_recv::realtime_100ns();
        let (wall, steps) = first_send_wall(10_000_000, Duration::from_millis(30));
        let after = crate::jxs_recv::realtime_100ns();
        assert_eq!(steps, 10_000_000);
        assert!(
            (before - 10_300_000..=after - 10_300_000).contains(&wall),
            "{wall} not 1.03 s before {before}..={after}"
        );
    }

    /// vstack#97: a picture has room for every bpp the link may step to: 1080p at 12 bpp.
    #[test]
    fn a_new_picture_has_room_for_the_highest_bpp() {
        let p = new_picture(1920, 1080, ChromaFormat::Yuv420);
        assert_eq!(p.bitstream_capacity(), 1920 * 1080 * 12 / 8);
        assert_eq!(
            (p.planes().width(), p.planes().height(), p.planes().chroma()),
            (1920, 1080, ChromaFormat::Yuv420)
        );
    }

    fn stats(in_flight: usize, progress_ms: u64) -> Stats {
        let s = Stats::default();
        s.in_flight.store(in_flight, Ordering::Relaxed);
        s.progress_ms.store(progress_ms, Ordering::Relaxed);
        s
    }

    #[test]
    fn the_wedge_alarm_raises_once_and_ends_on_progress_or_an_empty_pipeline() {
        let mut a = WedgeAlarm::default();
        let st = stats(1, 10_000);
        assert_eq!(
            a.step(&st, 11_000),
            None,
            "1 s without a packet is no wedge"
        );
        assert_eq!(
            a.step(&st, 12_500),
            Some(WedgeEvent::Raised {
                in_flight: 1,
                since: 2_500
            })
        );
        assert_eq!(a.step(&st, 20_000), None, "raised once, never repeated");
        // packets flow again
        st.progress_ms.store(20_100, Ordering::Relaxed);
        assert_eq!(a.step(&st, 20_200), Some(WedgeEvent::Recovered));
        assert_eq!(a.step(&st, 20_300), None);
        // a new wedge, then the pipeline empties with no packet (an abandoned session)
        assert!(matches!(
            a.step(&st, 30_000),
            Some(WedgeEvent::Raised { .. })
        ));
        st.in_flight.store(0, Ordering::Relaxed);
        assert_eq!(a.step(&st, 30_500), Some(WedgeEvent::Cleared));
        assert_eq!(a.step(&st, 60_000), None, "an idle link is no wedge");
    }
}
