//! The screens of one wall in step (vstack#130): one sender's pictures, cut for several outputs
//! of this box, change on all of them in the same refresh.
//!
//! - A picture is due at its sender's timecode on this box's clock, plus the reserve. The step
//!   between the two clocks is the least delayed arrival of the last seconds, one for all
//!   screens, and the first screen that asks sets a timecode's due time for the others: the
//!   same timecode is due at the same moment everywhere. No clock is touched.
//! - The outputs refresh at one rate, a constant part of a period apart. A due time between
//!   the first and the last of them would show on some a refresh earlier than on others, so it
//!   is moved past the last one. As the sender's clock drifts through a whole period this
//!   repeats or leaves out one picture, on every output at once.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use vdisplay_config::ScreenConfig;

/// Half of the time over which the least delayed arrival counts.
const WINDOW_NS: i64 = 5_000_000_000;
/// A step of the sender's timecode against this box's clock past this is another clock.
const NEW_CLOCK_NS: i64 = 1_000_000_000;
/// How long before a refresh its flip must be queued.
const BEFORE_NS: i64 = 2_000_000;
/// How long after the last output's refresh a flip surely goes to the next one.
const AFTER_NS: i64 = 500_000;
/// What a due time must move back out of the span for before it counts as out.
const HYSTERESIS_NS: i64 = 1_000_000;
/// The timecodes remembered: more than the pictures any screen holds.
const REMEMBERED: usize = 64;
/// An output that refreshed longer ago is not part of the span.
const LIVE_NS: i64 = 1_000_000_000;

/// One box's wall, shared by its screens.
pub struct Wall {
    base: Instant,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The least arrival minus timecode of this window and the one before (ns).
    least: Option<Least>,
    /// The due time given to each recent timecode.
    due: VecDeque<(i64, i64)>,
    /// The first refresh each recent timecode was shown in, on any output.
    shown: VecDeque<(i64, i64)>,
    /// Each output's last refresh and its period.
    outputs: BTreeMap<String, (i64, i64)>,
    /// The last due time was moved out of the span.
    moved: bool,
}

#[derive(Clone, Copy)]
struct Least {
    since: i64,
    now: i64,
    before: i64,
}

impl Least {
    fn lag(&self) -> i64 {
        self.now.min(self.before)
    }
}

impl Default for Wall {
    fn default() -> Self {
        Self {
            base: Instant::now(),
            state: Mutex::default(),
        }
    }
}

impl Wall {
    fn ns(&self, t: Instant) -> i64 {
        t.saturating_duration_since(self.base).as_nanos() as i64
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// When the picture stamped `timecode` (100 ns units) that arrived `at` is due: the same
    /// for every screen, `reserve` after the least delayed arrival.
    pub fn due(&self, timecode: i64, at: Instant, reserve: Duration) -> Instant {
        let at = self.ns(at);
        let mut s = self.lock();
        let given = s.due.iter().find(|(t, _)| *t == timecode).map(|d| d.1);
        let due = given.unwrap_or_else(|| {
            let lag = s.follow(timecode, at);
            let due = s.clear_of_refreshes(timecode * 100 + lag + reserve.as_nanos() as i64);
            remember(&mut s.due, (timecode, due));
            due
        });
        self.base + Duration::from_nanos(due.max(0) as u64)
    }

    /// Output `key` showed the picture stamped `timecode` in its refresh at `at`, which come
    /// `period` apart. `true` when another output showed it in another refresh.
    pub fn shown(&self, key: &str, timecode: i64, at: Instant, period: Duration) -> bool {
        let (at, period) = (self.ns(at), period.as_nanos() as i64);
        let mut s = self.lock();
        s.outputs.insert(key.to_string(), (at, period));
        let first = s.shown.iter().find(|(t, _)| *t == timecode).map(|d| d.1);
        match first {
            Some(first) => (at - first).abs() * 2 > period,
            None => {
                remember(&mut s.shown, (timecode, at));
                false
            }
        }
    }
}

fn remember(list: &mut VecDeque<(i64, i64)>, entry: (i64, i64)) {
    if list.len() == REMEMBERED {
        list.pop_front();
    }
    list.push_back(entry);
}

impl State {
    /// The step from the sender's clock to this box's (ns), with this arrival counted.
    fn follow(&mut self, timecode: i64, at: i64) -> i64 {
        let lag = at - timecode * 100;
        let fresh = Least {
            since: at,
            now: lag,
            before: lag,
        };
        let least = match self.least {
            Some(l) if (lag - l.lag()).abs() > NEW_CLOCK_NS => fresh,
            Some(l) if at - l.since > WINDOW_NS => Least {
                before: l.now,
                ..fresh
            },
            Some(l) => Least {
                now: l.now.min(lag),
                ..l
            },
            None => fresh,
        };
        self.least = Some(least);
        least.lag()
    }

    /// `due`, moved past the span between the outputs' refreshes when it falls into it.
    fn clear_of_refreshes(&mut self, due: i64) -> i64 {
        let Some(newest) = self.outputs.values().map(|o| o.0).max() else {
            return due;
        };
        self.outputs.retain(|_, o| newest - o.0 < LIVE_NS);
        let Some(&(from, period)) = self.outputs.values().next() else {
            return due;
        };
        if period <= 0 {
            return due;
        }
        let half = period / 2;
        let phase = |t: i64| (t - from + half).rem_euclid(period) - half;
        let first = self.outputs.values().map(|o| phase(o.0)).min();
        let last = self.outputs.values().map(|o| phase(o.0)).max();
        let hold = if self.moved { HYSTERESIS_NS } else { 0 };
        let start = first.unwrap_or(0) - BEFORE_NS - hold;
        let len = last.unwrap_or(0) + AFTER_NS - start;
        if len > half {
            // spread over the period: no moment is clear of all of them
            self.moved = false;
            return due;
        }
        let into = (due - from - start).rem_euclid(period);
        self.moved = into < len;
        if self.moved {
            due - into + len
        } else {
            due
        }
    }
}

/// A screen's place in the wall: its key, and its config, which says whether it is in one.
pub struct Seat {
    pub wall: Arc<Wall>,
    pub key: String,
    pub config: watch::Receiver<ScreenConfig>,
}

impl Seat {
    /// The wall's reserve; `None` = the screen plays alone.
    pub fn reserve(&self) -> Option<Duration> {
        let ms = self.config.borrow().video.wall_reserve_ms?;
        Some(Duration::from_millis(ms.into()))
    }
}

#[cfg(test)]
#[path = "wall_tests.rs"]
mod tests;
