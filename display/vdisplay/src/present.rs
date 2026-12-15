//! Draw on arrival (vstack#51, ROZHODNUTÉ 9.12.2026). On cam1 the picture's wait for the sound
//! (84-108 ms) was the factor in camera-box's capture loss: a held SDK frame was drawn ~100 ms
//! after decode (read from DRAM, not cache) and the SDK decoded into 3-5 buffers in turn. So a
//! frame is drawn into an output buffer the moment it arrives and its SDK buffer goes back at
//! once; the DRAWN buffers are the delay line ([`crate::pipeline::Shared`] of [`Drawn`]), and a
//! flip thread scans the due one out. The copy is paced in strips across the slack the wait
//! gives ([`pace`]), so it is not one memory burst.
//!
//! The pure parts live here: the arrival [`Mailbox`], the buffer [`Pool`] and its [`Drawn`]
//! token, [`pool_max`], [`pace`], [`strips`] and [`draw_paced`]. The ioctls stay in `kms.rs`.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::counters::Counters;
use crate::draw::{drawable, ColumnMaps, OutFormat, Picture, FOURCC_UYVY};
use crate::pipeline::{DelayItem, VideoFrame, MAX_HELD_BYTES, MAX_HELD_FRAMES};

/// The newest frame that arrived and is not drawn yet: one slot, a newer frame replaces it (the
/// replaced one counts as dropped, the newest wins as in the delay line).
pub struct Mailbox<F> {
    slot: Mutex<Slot<F>>,
    ready: Condvar,
}

struct Slot<F> {
    frame: Option<(F, Instant)>,
    /// A [`Mailbox::wake`] not yet seen by a take.
    woken: bool,
    /// Moved by each [`Mailbox::cut`] (the screen's source left, vstack#79): a frame in the slot
    /// was put after the last cut, so it is of this epoch.
    epoch: u64,
}

impl<F> Default for Mailbox<F> {
    fn default() -> Self {
        Self {
            slot: Mutex::new(Slot {
                frame: None,
                woken: false,
                epoch: 0,
            }),
            ready: Condvar::new(),
        }
    }
}

impl<F> Mailbox<F> {
    /// A frame arrived `at`: it replaces one still waiting (counted `video_dropped`).
    pub fn put(&self, frame: F, at: Instant, counters: &Counters) {
        let old = self
            .slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .frame
            .replace((frame, at));
        self.ready.notify_one();
        if old.is_some() {
            Counters::add(&counters.video_dropped, 1);
        }
        // the replaced frame (an SDK buffer) goes back here, outside the lock
        drop(old);
    }

    /// The waiting frame and its arrival, waiting up to `timeout` for one; `None` at once after
    /// a [`Self::wake`].
    pub fn take(&self, timeout: Duration) -> Option<(F, Instant)> {
        self.take_tagged(timeout).map(|(f, at, _)| (f, at))
    }

    /// [`Self::take`] with the frame's epoch (the cuts before it, [`Self::cut`]).
    pub fn take_tagged(&self, timeout: Duration) -> Option<(F, Instant, u64)> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((f, at)) = slot.frame.take() {
                return Some((f, at, slot.epoch));
            }
            if std::mem::take(&mut slot.woken) {
                return None;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            slot = self
                .ready
                .wait_timeout(slot, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Make the next [`Self::take`] with no frame return at once (a stop: the caller checks its
    /// flag after each take).
    pub fn wake(&self) {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).woken = true;
        self.ready.notify_all();
    }

    /// The cuts so far ([`Self::cut`]).
    pub fn epoch(&self) -> u64 {
        self.slot.lock().unwrap_or_else(|e| e.into_inner()).epoch
    }

    /// The screen's source left (vstack#79): the waiting frame goes and the epoch moves, under
    /// one lock, so a frame taken later is known to be of a next source.
    pub fn cut(&self) {
        let old = {
            let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            slot.epoch += 1;
            slot.frame.take()
        };
        self.ready.notify_all();
        drop(old);
    }

    /// Let the waiting frame go (the source is gone).
    pub fn clear(&self) {
        let old = self
            .slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .frame
            .take();
        drop(old);
    }
}

/// One output's buffers by index: which are free to draw into, how many exist, the most there may
/// be. Index 0 is scanned out at open (cleared), so it starts taken ([`Drawn::on_screen`]).
pub struct Pool {
    free: Mutex<Vec<usize>>,
    made: AtomicUsize,
    max: usize,
}

/// What [`Pool::acquire`] hands the drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acquire {
    /// A made buffer nobody uses.
    Free(usize),
    /// None free: make buffer `n` (the next index), then [`Pool::made`] or [`Pool::unmake`].
    Make(usize),
    /// None free and [`Pool::max`] made: nothing to draw into.
    Full,
}

impl Pool {
    /// A pool of `made` buffers (index 0 on screen, the others free), at most `max`. Its free
    /// list's room for `max` is reserved here: no allocation per frame.
    pub fn new(made: usize, max: usize) -> Arc<Self> {
        let max = max.max(made);
        let mut free = Vec::with_capacity(max);
        free.extend((1..made).rev());
        Arc::new(Self {
            free: Mutex::new(free),
            made: AtomicUsize::new(made),
            max,
        })
    }

    /// The most buffers this pool makes.
    pub fn max(&self) -> usize {
        self.max
    }

    /// How many buffers exist.
    pub fn count(&self) -> usize {
        self.made.load(Ordering::Acquire)
    }

    /// How many are free now.
    pub fn free_count(&self) -> usize {
        self.free.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// A buffer to draw into: a free one, else the next to make, else none. Only the drawer
    /// calls it (one thread), so a `Make(n)` is the next index until it is made or given up.
    pub fn acquire(&self) -> Acquire {
        if let Some(i) = self.free.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Acquire::Free(i);
        }
        let n = self.made.load(Ordering::Acquire);
        if n < self.max {
            Acquire::Make(n)
        } else {
            Acquire::Full
        }
    }

    /// Buffer `n` of a [`Acquire::Make`] exists now (it is the drawer's, not free).
    pub fn made(&self, n: usize) {
        self.made.store(n + 1, Ordering::Release);
    }

    /// A buffer is free again (its [`Drawn`] dropped).
    fn release(&self, i: usize) {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if !free.contains(&i) {
            free.push(i);
        }
    }
}

/// The most buffers an output of `buffer_bytes` each may make: the delay line's bound by frames
/// and by bytes ([`MAX_HELD_FRAMES`], [`MAX_HELD_BYTES`]), plus the one on screen, the one whose
/// flip is pending and the one being drawn.
pub fn pool_max(buffer_bytes: usize) -> usize {
    MAX_HELD_FRAMES
        .min(MAX_HELD_BYTES / buffer_bytes.max(1))
        .max(1)
        + 3
}

/// A drawn (or scanned-out) output buffer: its index, its size, when its copy took; dropping it
/// gives the buffer back to its pool. The delay line holds these instead of SDK frames.
pub struct Drawn {
    pub idx: usize,
    pub bytes: usize,
    /// The copy's own time (the strips, not the pauses between them).
    pub draw: Duration,
    /// Cleared to black, not a source's picture (vstack#79): the flip thread shows it but does
    /// not count it presented.
    pub black: bool,
    pool: Arc<Pool>,
}

impl Drawn {
    /// Buffer `idx` of `pool`, taken by the drawer.
    pub fn new(idx: usize, bytes: usize, pool: &Arc<Pool>) -> Self {
        Self {
            idx,
            bytes,
            draw: Duration::ZERO,
            black: false,
            pool: pool.clone(),
        }
    }

    /// The buffer the open scans out (index 0): freed once another is on screen.
    pub fn on_screen(bytes: usize, pool: &Arc<Pool>) -> Self {
        Self::new(0, bytes, pool)
    }

    /// From `pool` (a flip thread skips a token left from an output it no longer drives).
    pub fn is_of(&self, pool: &Arc<Pool>) -> bool {
        Arc::ptr_eq(&self.pool, pool)
    }
}

impl Drop for Drawn {
    fn drop(&mut self) {
        self.pool.release(self.idx);
    }
}

impl DelayItem for Drawn {
    fn bytes(&self) -> usize {
        self.bytes
    }
    fn is_black(&self) -> bool {
        self.black
    }
}

/// The most a copy is spread over (a 1080p UYVY copy is ~1.3 ms on cam1 in one burst).
pub const PACE_MAX: Duration = Duration::from_millis(8);
/// What is kept of the wait for the flip itself: the paced copy ends this much before the frame
/// is due.
pub const PACE_MARGIN: Duration = Duration::from_millis(5);
/// The strips a paced copy is made of.
pub const PACE_STRIPS: usize = 8;

/// How long a copy may be spread over when the picture waits `hold` for the sound: the wait less
/// [`PACE_MARGIN`], at most [`PACE_MAX`]; no wait = one burst (the frame is due at once).
pub fn pace(hold: Duration) -> Duration {
    hold.saturating_sub(PACE_MARGIN).min(PACE_MAX)
}

/// `height` rows in [`PACE_STRIPS`] strips (fewer for a short picture), in order, each non-empty,
/// together exactly `0..height`.
pub fn strips(height: usize) -> impl Iterator<Item = Range<usize>> {
    let n = PACE_STRIPS.min(height).max(1);
    (0..n).map(move |i| i * height / n..(i + 1) * height / n)
}

/// Draw `height` rows through `draw_rows` (a strip each call, `false` = not drawable: stop): all
/// at once with no `pace`, else strip by strip with `sleep` between them so the copy ends around
/// `pace` after it started. `Some(copy time)` (the strips' own time) or `None`.
pub fn draw_paced(
    height: usize,
    pace: Duration,
    draw_rows: impl FnMut(Range<usize>) -> bool,
    sleep: impl FnMut(Duration),
) -> Option<Duration> {
    draw_paced_by(height, pace, draw_rows, sleep, Instant::now)
}

/// [`draw_paced`] on the clock `now` (a test runs it on its own).
pub fn draw_paced_by(
    height: usize,
    pace: Duration,
    mut draw_rows: impl FnMut(Range<usize>) -> bool,
    mut sleep: impl FnMut(Duration),
    mut now: impl FnMut() -> Instant,
) -> Option<Duration> {
    let started = now();
    if pace.is_zero() {
        return draw_rows(0..height).then(|| now().saturating_duration_since(started));
    }
    let n = PACE_STRIPS.min(height).max(1) as u32;
    let mut copying = Duration::ZERO;
    for (i, rows) in strips(height).enumerate() {
        // the copy so far should have taken i/n of the pace: wait out what is left of it (none
        // before the first strip)
        let behind = (pace * i as u32 / n).saturating_sub(now().saturating_duration_since(started));
        if !behind.is_zero() {
            sleep(behind);
        }
        let t = now();
        if !draw_rows(rows) {
            return None;
        }
        copying += now().saturating_duration_since(t);
    }
    Some(copying)
}

/// What the drawer draws into: an output's buffers by index (`KmsOutput` on a box).
pub trait Canvas {
    /// The buffers' pixel format.
    fn format(&self) -> OutFormat;
    /// The output's height in rows.
    fn height(&self) -> usize;
    /// One buffer's size.
    fn buffer_bytes(&self) -> usize;
    /// Make one more buffer: its index.
    fn add_buffer(&self) -> anyhow::Result<usize>;
    /// Clear buffer `idx` to black (vstack#79); `false` = no such buffer.
    fn clear(&self, idx: usize) -> bool;
    /// Draw rows `rows` of a frame into buffer `idx`; `false` = not drawable.
    fn draw_rows(
        &self,
        idx: usize,
        fourcc: u32,
        pic: Picture<'_>,
        rows: Range<usize>,
        maps: &mut ColumnMaps,
    ) -> bool;
}

/// What the flip thread scans out through: an output's buffers by index (`KmsOutput` on a box).
pub trait Screen {
    /// What the log names it by.
    fn label(&self) -> &str;
    /// Flip buffer `idx` in on the next vblank and wait for it (presented).
    fn flip_to(&self, idx: usize) -> anyhow::Result<()>;
}

/// The drawer of one output open: what it keeps across frames (the scaling's maps, what it has
/// said once).
pub struct Drawer {
    maps: ColumnMaps,
    warned_fourcc: Option<u32>,
    noted_conversion: bool,
    warned_grow: bool,
    sleep: fn(Duration),
}

impl Default for Drawer {
    fn default() -> Self {
        Self {
            maps: ColumnMaps::default(),
            warned_fourcc: None,
            noted_conversion: false,
            warned_grow: false,
            sleep: std::thread::sleep,
        }
    }
}

impl Drawer {
    /// Draw `frame` into a free buffer of `out` (made when none is free, up to `pool`'s bound),
    /// paced across the picture's wait `hold` ([`pace`]); the frame (the SDK's buffer) goes
    /// back the moment it is drawn, whatever the wait. `Some` = the drawn buffer for the delay
    /// line; `None` = nothing to show (not drawable: `video_unreadable`; no buffer:
    /// `video_dropped`).
    pub fn draw<F: VideoFrame>(
        &mut self,
        out: &impl Canvas,
        pool: &Arc<Pool>,
        frame: F,
        hold: Duration,
        counters: &Counters,
    ) -> Option<Drawn> {
        let format = out.format();
        let fourcc = frame.fourcc();
        if !drawable(fourcc, format) {
            // UYVY on an XRGB8888 output (the input reconnects for BGRX), or a FourCC the
            // receiver never asks for.
            Counters::add(&counters.video_unreadable, 1);
            if self.warned_fourcc != Some(fourcc) {
                let out = format.name();
                tracing::warn!(
                    "video: frames in FourCC {fourcc:#010x} cannot be drawn on a {out} output"
                );
                self.warned_fourcc = Some(fourcc);
            }
            return None;
        }
        if format.is_yuv() && fourcc != FOURCC_UYVY && !self.noted_conversion {
            let out = format.name();
            tracing::info!(
                "video: frames in FourCC {fourcc:#010x} (alpha) are converted to {out} per frame"
            );
            self.noted_conversion = true;
        }
        let idx = self.buffer(out, pool, counters)?;
        // taken before the draw: a failed one gives the buffer back when it drops
        let mut drawn = Drawn::new(idx, out.buffer_bytes(), pool);
        let maps = &mut self.maps;
        let copy = draw_paced(
            out.height(),
            pace(hold),
            |rows| out.draw_rows(idx, fourcc, frame.picture(), rows, maps),
            self.sleep,
        );
        // the SDK's buffer goes back the moment it is drawn
        drop(frame);
        match copy {
            Some(t) => {
                drawn.draw = t;
                Some(drawn)
            }
            None => {
                Counters::add(&counters.video_unreadable, 1);
                None
            }
        }
    }

    /// A buffer to draw into: a free one, else a new one (up to `pool`'s bound); `None` = none
    /// (`video_dropped`).
    fn buffer(
        &mut self,
        out: &impl Canvas,
        pool: &Arc<Pool>,
        counters: &Counters,
    ) -> Option<usize> {
        match pool.acquire() {
            Acquire::Free(i) => Some(i),
            Acquire::Make(n) => match out.add_buffer() {
                Ok(i) if i == n => {
                    pool.made(n);
                    Some(i)
                }
                made => {
                    if !self.warned_grow {
                        tracing::warn!(
                            "video: a buffer beyond {n}: {}; the picture waits in fewer",
                            made.map_or_else(|e| format!("{e:#}"), |i| format!("index {i}"))
                        );
                        self.warned_grow = true;
                    }
                    Counters::add(&counters.video_dropped, 1);
                    None
                }
            },
            Acquire::Full => {
                Counters::add(&counters.video_dropped, 1);
                None
            }
        }
    }

    /// A buffer of `out` cleared to black, for the screen whose source left (vstack#79): the old
    /// source's last picture must not stay on screen. `None` = no buffer to clear.
    pub fn black(
        &mut self,
        out: &impl Canvas,
        pool: &Arc<Pool>,
        counters: &Counters,
    ) -> Option<Drawn> {
        let idx = self.buffer(out, pool, counters)?;
        // taken first: a failed clear gives the buffer back when it drops
        let mut drawn = Drawn::new(idx, out.buffer_bytes(), pool);
        if !out.clear(idx) {
            return None;
        }
        drawn.black = true;
        Some(drawn)
    }
}

#[cfg(test)]
#[path = "present_tests.rs"]
mod tests;

/// The log capture `present`'s tests use, for the pipeline's tests too.
#[cfg(test)]
pub(crate) use tests::logged as tests_logged;
