//! vstack#97 item 5: the production NDI send runs on a thread of its own, so a late NDI receiver
//! never costs a captured frame.
//!
//! `NDIlib_send_send_video_v2` is synchronous. It blocks while the receiver's TCP connection is
//! backed up. On the capture thread that block held up the V4L2 dequeue, and the 4-buffer queue
//! (66 ms at 60 fps) ran dry, so the driver dropped frames. On PP 18.12.2026 at 18:07:01, cam6 and
//! cam7 blocked 37+62 ms and 42 ms at the same instant, behind one late receiver (shading's
//! service on strih-pp), and lost 3 and 1 captured frames. JPEG XS, the program path, lost them
//! too.
//!
//! The capture thread copies an emitted frame into a pooled buffer and hands it over with its
//! timecodes. That is [`NdiHandoff::offer`], which never waits. The `ndi-send` thread
//! ([`spawn`]) sends the frame. At most one frame waits; a newer one replaces it. A replaced frame
//! is an NDI-only loss, counted in [`NdiHandoff::take_window`] with the frames that went out. The
//! capture and JPEG XS lose nothing.
//!
//! The thread runs on the capture core ([`ndi_send_cores`]) at [`NDI_SEND_FIFO_PRIORITY`]: the
//! capture preempts it on every frame, and the general cores stay with JPEG XS. A send that never returns ([`NDI_SEND_WEDGE`]) is
//! a wedged NDI library: vcapture exits with [`NDI_SEND_WEDGE_EXIT_CODE`] and systemd restarts it, as
//! the #945 capture wedge (25 s, exit 79) did while the send ran on the capture thread.
//!
//! While there is no sender (the output is off, vstack#173) the hand-off takes no frame: the capture
//! thread copies nothing.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Free buffers kept for reuse: one being sent, one waiting, one being filled.
pub const POOL_CAP: usize = 3;

/// How long the send thread waits for a frame before it runs its `tick` anyway (the NDI
/// re-announce check runs while no frame comes).
pub const IDLE_TICK: Duration = Duration::from_millis(500);

/// The cores the `ndi-send` thread is pinned to on a box with `capture_core` (vstack#97); None
/// leaves it where it is (a single-core box has no capture core).
///
/// The NDI SDK's encode inside the send costs about half a core (cam6: 53 %). On the capture
/// core it runs where 1.9.9's capture thread ran it, and the capture (FIFO 90) preempts it on
/// every frame. 1.9.12 ran it on the general cores at FIFO 60, where it preempted the JPEG XS
/// encoders and packet thread (SCHED_OTHER) and the paced slices went out late (PP cam6/cam7).
/// Its priority there is [`ndi_send_fifo`].
pub fn ndi_send_cores(capture_core: Option<usize>) -> Option<Vec<usize>> {
    capture_core.map(|core| vec![core])
}

/// The priority of a PREEMPT_RT kernel's threaded IRQ handlers (the kernel's default, 50). On
/// such a kernel the capture IRQs are on the capture core.
pub const PREEMPT_RT_IRQ_THREAD_PRIORITY: i32 = 50;

/// SCHED_FIFO priority of the `ndi-send` thread on the capture core.
pub const NDI_SEND_FIFO_PRIORITY: i32 = 45;
const _: () = assert!(NDI_SEND_FIFO_PRIORITY < PREEMPT_RT_IRQ_THREAD_PRIORITY);
// `affinity` is Linux only; the probe tools also build for Windows.
#[cfg(target_os = "linux")]
const _: () = assert!(NDI_SEND_FIFO_PRIORITY < crate::affinity::CAPTURE_FIFO_PRIORITY);

/// The `ndi-send` thread's SCHED_FIFO priority (None: SCHED_OTHER), once the setup knows whether
/// the thread is `pinned_to_capture_core` and the kernel is `preempt_rt`.
///
/// On the capture core it takes [`NDI_SEND_FIFO_PRIORITY`]. At SCHED_OTHER it shared the core
/// with the NDI SDK's own `ndis:*` threads and got 44 % of the ~53 % it needs: 14 % of the NDI
/// frames were dropped (PP cam6, 1.9.14). The capture still preempts it. Not pinned there (no
/// capture core, or the pin failed), it shares the JPEG XS cores, where FIFO would preempt them.
/// On a PREEMPT_RT kernel it stays SCHED_OTHER: the capture core's timer, RCU and softirq
/// threads run below 45 there, and no RT box was measured.
pub fn ndi_send_fifo(pinned_to_capture_core: bool, preempt_rt: bool) -> Option<i32> {
    (pinned_to_capture_core && !preempt_rt).then_some(NDI_SEND_FIFO_PRIORITY)
}

/// One frame's sends (with its repeats) or the look after them still running after this long: the NDI
/// library is wedged.
pub const NDI_SEND_WEDGE: Duration = Duration::from_secs(25);

/// The exit code of a wedged NDI send (77-81 are taken by the other watchdogs).
pub const NDI_SEND_WEDGE_EXIT_CODE: i32 = 82;

/// Whether a send busy for `busy_for` (None = idle) is wedged.
pub fn is_wedged(busy_for: Option<Duration>) -> bool {
    busy_for.is_some_and(|d| d >= NDI_SEND_WEDGE)
}

/// The CRITICAL line logged before the wedge exit.
pub fn wedge_message(busy_for: Duration) -> String {
    format!(
        "vstack#97 NDI send WEDGED: the NDI library has not returned for {:.1} s (limit {} s); \
         the capture and JPEG XS kept running, NDI sent nothing — exiting now (code {}) so \
         systemd restarts vcapture with a fresh NDI sender",
        busy_for.as_secs_f64(),
        NDI_SEND_WEDGE.as_secs(),
        NDI_SEND_WEDGE_EXIT_CODE
    )
}

/// One emitted frame for the NDI send.
#[derive(Debug)]
pub struct NdiJob<I> {
    /// A pooled copy of the frame's bytes.
    pub buf: Vec<u8>,
    /// Its format (width, height, FourCC, stride).
    pub info: I,
    /// The timecodes it goes out with: the starvation repeats first, then the frame's own.
    pub timecodes: Vec<i64>,
}

#[derive(Debug)]
struct Slot<I> {
    waiting: Option<NdiJob<I>>,
    free: Vec<Vec<u8>>,
    /// Whether frames are taken: there is a sender.
    takes: bool,
    stopping: bool,
    /// NDI frames (timecodes) replaced while waiting, since the last `take_window`.
    dropped: u64,
    /// NDI frames (timecodes) the send thread finished, since the last `take_window`.
    sent: u64,
    /// When the send thread took the frame it is sending, or began its look after one; None while it
    /// waits for a frame.
    busy_since: Option<Instant>,
}

/// The NDI send's 5 s window: what went out and what a newer frame replaced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NdiWindow {
    pub sent: u64,
    pub dropped: u64,
}

type Shared<I> = Arc<(Mutex<Slot<I>>, Condvar)>;

/// A buffer back into the free list, up to [`POOL_CAP`] (a surplus one is freed).
fn keep(free: &mut Vec<Vec<u8>>, buf: Vec<u8>) {
    if free.len() < POOL_CAP {
        free.push(buf);
    }
}

fn lock<I>(s: &Shared<I>) -> MutexGuard<'_, Slot<I>> {
    // a poisoned slot still holds valid buffers and counts: the panic was elsewhere
    s.0.lock().unwrap_or_else(|p| p.into_inner())
}

/// The capture thread's end. Dropping it stops the send thread.
#[derive(Debug)]
pub struct NdiHandoff<I> {
    shared: Shared<I>,
}

/// The send thread's end.
#[derive(Debug)]
pub struct NdiReceiver<I> {
    shared: Shared<I>,
}

/// What [`NdiReceiver::next`] got.
#[derive(Debug)]
pub enum Next<I> {
    Job(NdiJob<I>),
    /// No frame within the wait.
    Idle,
    /// The handoff was dropped: the capture loop ended.
    Stop,
}

/// A connected handoff and receiver.
pub fn channel<I>() -> (NdiHandoff<I>, NdiReceiver<I>) {
    let shared: Shared<I> = Arc::new((
        Mutex::new(Slot {
            waiting: None,
            free: Vec::new(),
            takes: true,
            stopping: false,
            dropped: 0,
            sent: 0,
            busy_since: None,
        }),
        Condvar::new(),
    ));
    (
        NdiHandoff {
            shared: Arc::clone(&shared),
        },
        NdiReceiver { shared },
    )
}

impl<I> NdiHandoff<I> {
    /// Hand one emitted frame over: `data` is copied into a pooled buffer, outside the lock. It
    /// never waits for the send. If a frame is still waiting, this one replaces it, and its
    /// timecodes count as dropped. Returns whether one was replaced. While no frames are taken it does
    /// nothing.
    pub fn offer(&self, data: &[u8], info: I, timecodes: Vec<i64>) -> bool {
        let mut buf = {
            let mut s = lock(&self.shared);
            if !s.takes {
                return false;
            }
            s.free.pop().unwrap_or_default()
        };
        buf.clear();
        buf.extend_from_slice(data);
        let job = NdiJob {
            buf,
            info,
            timecodes,
        };
        let mut s = lock(&self.shared);
        if !s.takes {
            return false; // the sender ended during the copy
        }
        let replaced = s.waiting.replace(job);
        let was = replaced.is_some();
        if let Some(old) = replaced {
            s.dropped += old.timecodes.len() as u64;
            keep(&mut s.free, old.buf);
        }
        drop(s);
        self.shared.1.notify_one();
        was
    }

    /// The NDI frames sent and dropped since the last call (the 5 s window). A frame still being
    /// sent counts in the window its send finishes in.
    pub fn take_window(&self) -> NdiWindow {
        let mut s = lock(&self.shared);
        NdiWindow {
            sent: std::mem::take(&mut s.sent),
            dropped: std::mem::take(&mut s.dropped),
        }
    }

    /// How long the send thread has been at its current frame or look at `now`; None while idle.
    pub fn busy_for(&self, now: Instant) -> Option<Duration> {
        lock(&self.shared)
            .busy_since
            .map(|t| now.saturating_duration_since(t))
    }
}

impl<I> Drop for NdiHandoff<I> {
    fn drop(&mut self) {
        lock(&self.shared).stopping = true;
        self.shared.1.notify_all();
    }
}

impl<I> NdiReceiver<I> {
    /// The waiting frame, waiting up to `wait` for one. Once the handoff is dropped it is `Stop`,
    /// even with a frame waiting: a send at shutdown could block behind a late receiver.
    pub fn next(&self, wait: Duration) -> Next<I> {
        let s = lock(&self.shared);
        let (mut s, _) = self
            .shared
            .1
            .wait_timeout_while(s, wait, |s| s.waiting.is_none() && !s.stopping)
            .unwrap_or_else(|p| p.into_inner());
        if s.stopping {
            Next::Stop
        } else if let Some(job) = s.waiting.take() {
            s.busy_since = Some(Instant::now());
            Next::Job(job)
        } else {
            Next::Idle
        }
    }

    /// A frame's sends are done: its `sent` timecodes count, its buffer goes back for reuse.
    pub fn finish(&self, buf: Vec<u8>, sent: u64) {
        let mut s = lock(&self.shared);
        s.sent += sent;
        s.busy_since = None;
        keep(&mut s.free, buf);
    }

    /// Whether frames are taken from now on. When not, the one that waits is not sent, and the buffers
    /// are freed.
    pub fn take_frames(&self, takes: bool) {
        let mut s = lock(&self.shared);
        s.takes = takes;
        if !takes {
            let held = (s.waiting.take(), std::mem::take(&mut s.free));
            // megabytes to free, and the capture thread may want the lock
            drop(s);
            drop(held);
        }
    }

    /// Runs the look between two frames, which counts as busy: it may end one sender and start another
    /// (a re-announce, the output off and on), and a library that never returns from that is a wedge too.
    fn look(&self, tick: impl FnOnce() -> bool) {
        lock(&self.shared).busy_since = Some(Instant::now());
        self.take_frames(tick());
        lock(&self.shared).busy_since = None;
    }
}

/// The send loop: each handed-over frame goes out once per timecode through `send`, and `tick`
/// runs after each frame and on every idle wait (the NDI re-announce check) and says whether there is
/// a sender for the next frame. Both get `state` (the NDI sender). It ends when the handoff is dropped;
/// a frame still waiting then is not sent. Every timecode handed to `send` counts as sent (a send
/// error is the sender's to log).
pub fn run<I, S>(
    rx: NdiReceiver<I>,
    mut state: S,
    mut send: impl FnMut(&mut S, &[u8], &I, i64),
    mut tick: impl FnMut(&mut S) -> bool,
) {
    loop {
        match rx.next(IDLE_TICK) {
            Next::Job(job) => {
                for &tc in &job.timecodes {
                    send(&mut state, &job.buf, &job.info, tc);
                }
                rx.finish(job.buf, job.timecodes.len() as u64);
                rx.look(|| tick(&mut state));
            }
            Next::Idle => rx.look(|| tick(&mut state)),
            Next::Stop => return,
        }
    }
}

/// [`run`] on a new thread named `ndi-send`; `setup` runs first on that thread (pinning).
pub fn spawn<I: Send + 'static, S: Send + 'static>(
    rx: NdiReceiver<I>,
    setup: impl FnOnce() + Send + 'static,
    state: S,
    send: impl FnMut(&mut S, &[u8], &I, i64) + Send + 'static,
    tick: impl FnMut(&mut S) -> bool + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("ndi-send".into())
        .spawn(move || {
            setup();
            run(rx, state, send, tick);
        })
}

/// How [`join_within`] ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Joined {
    Done,
    Panicked,
    /// Still running after the limit (a send blocked behind a hung receiver): left detached.
    StillRunning,
}

/// Joins the send thread, waiting at most `limit`, so a wedged send never blocks the shutdown
/// (the self-heal exits and the stats sidecar come after it).
pub fn join_within(h: JoinHandle<()>, limit: Duration) -> Joined {
    let deadline = Instant::now() + limit;
    while !h.is_finished() {
        if Instant::now() >= deadline {
            return Joined::StillRunning;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    match h.join() {
        Ok(()) => Joined::Done,
        Err(_) => Joined::Panicked,
    }
}

#[cfg(test)]
#[path = "ndi_send_thread_tests.rs"]
mod tests;
