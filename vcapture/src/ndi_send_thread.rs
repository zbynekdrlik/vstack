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
//! is an NDI-only loss, counted in [`NdiHandoff::take_dropped`]. The capture and JPEG XS lose
//! nothing.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Free buffers kept for reuse: one being sent, one waiting, one being filled.
pub const POOL_CAP: usize = 3;

/// How long the send thread waits for a frame before it runs its `tick` anyway (the NDI
/// re-announce check runs while no frame comes).
pub const IDLE_TICK: Duration = Duration::from_millis(500);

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
    stopping: bool,
    /// NDI frames (timecodes) replaced while waiting, since the last `take_dropped`.
    dropped: u64,
}

type Shared<I> = Arc<(Mutex<Slot<I>>, Condvar)>;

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
            stopping: false,
            dropped: 0,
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
    /// timecodes count as dropped. Returns whether one was replaced.
    pub fn offer(&self, data: &[u8], info: I, timecodes: Vec<i64>) -> bool {
        let mut buf = lock(&self.shared).free.pop().unwrap_or_default();
        buf.clear();
        buf.extend_from_slice(data);
        let job = NdiJob {
            buf,
            info,
            timecodes,
        };
        let s = lock(&self.shared);
        // the capture thread waits until the send took the previous frame (bounded)
        let (mut s, _) = self
            .shared
            .1
            .wait_timeout_while(s, Duration::from_secs(1), |s| {
                s.waiting.is_some() && !s.stopping
            })
            .unwrap_or_else(|p| p.into_inner());
        let replaced = s.waiting.replace(job);
        let was = replaced.is_some();
        if let Some(old) = replaced {
            s.dropped += old.timecodes.len() as u64;
            if s.free.len() < POOL_CAP {
                s.free.push(old.buf);
            }
        }
        drop(s);
        self.shared.1.notify_all();
        was
    }

    /// The NDI frames dropped since the last call (the 5 s window).
    pub fn take_dropped(&self) -> u64 {
        std::mem::take(&mut lock(&self.shared).dropped)
    }
}

impl<I> Drop for NdiHandoff<I> {
    fn drop(&mut self) {
        lock(&self.shared).stopping = true;
        self.shared.1.notify_all();
    }
}

impl<I> NdiReceiver<I> {
    /// The waiting frame, waiting up to `wait` for one.
    pub fn next(&self, wait: Duration) -> Next<I> {
        let s = lock(&self.shared);
        let (mut s, _) = self
            .shared
            .1
            .wait_timeout_while(s, wait, |s| s.waiting.is_none() && !s.stopping)
            .unwrap_or_else(|p| p.into_inner());
        if let Some(job) = s.waiting.take() {
            self.shared.1.notify_all();
            Next::Job(job)
        } else if s.stopping {
            Next::Stop
        } else {
            Next::Idle
        }
    }

    /// A sent frame's buffer, back for reuse.
    pub fn give_back(&self, buf: Vec<u8>) {
        let mut s = lock(&self.shared);
        if s.free.len() < POOL_CAP {
            s.free.push(buf);
        }
    }
}

/// The send loop: each handed-over frame goes out once per timecode through `send`, and `tick`
/// runs after each frame and on every idle wait (the NDI re-announce check). It ends when the
/// handoff is dropped; a frame still waiting then is not sent.
pub fn run<I>(rx: NdiReceiver<I>, mut send: impl FnMut(&[u8], &I, i64), mut tick: impl FnMut()) {
    loop {
        match rx.next(IDLE_TICK) {
            Next::Job(job) => {
                for &tc in &job.timecodes {
                    send(&job.buf, &job.info, tc);
                }
                rx.give_back(job.buf);
                tick();
            }
            Next::Idle => tick(),
            Next::Stop => return,
        }
    }
}

/// [`run`] on a new thread named `ndi-send`; `setup` runs first on that thread (pinning).
pub fn spawn<I: Send + 'static>(
    rx: NdiReceiver<I>,
    setup: impl FnOnce() + Send + 'static,
    send: impl FnMut(&[u8], &I, i64) + Send + 'static,
    tick: impl FnMut() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("ndi-send".into())
        .spawn(move || {
            setup();
            run(rx, send, tick);
        })
}

#[cfg(test)]
#[path = "ndi_send_thread_tests.rs"]
mod tests;
