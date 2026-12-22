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
//! - Where no moment is clear of all outputs (two rates, or refreshes far apart), each output
//!   keeps its pictures clear of its own refresh, and the status says why they are not in step.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use vdisplay_config::ScreenConfig;

use crate::counters::Counters;

/// Half of the time over which the least delayed arrival counts.
const WINDOW_NS: i64 = 5_000_000_000;
/// A step of the sender's timecode against this box's clock past this is another clock.
const NEW_CLOCK_NS: i64 = 1_000_000_000;
/// Every arrival later than the step allows by this much, for this long, is a new step: the
/// sender's clock was set back, or one picture was stamped ahead.
const STEP_NS: i64 = 20_000_000;
const STEP_RUN_NS: i64 = 500_000_000;
/// How long before a refresh its picture is due at the latest: waking up and queueing the flip
/// took up to 2.5 ms on cam3 (22.12.2026).
const BEFORE_NS: i64 = 4_000_000;
/// The other screens get a picture this soon after the first: later the same timecode is another
/// picture's, of a sender whose clock was set back.
const GIVEN_NS: i64 = 100_000_000;
/// How long after the last output's refresh a flip surely goes to the next one: the card's stamps
/// of one output's refreshes lie up to 0.67 ms (its blank lines) off a constant period.
const AFTER_NS: i64 = 1_500_000;
/// How much less than half a period the outputs' refreshes may lie apart: past the half, the
/// refresh of one would belong to the next of another.
const HALF_LESS_NS: i64 = 2_000_000;
/// What a due time must move back out of the span for before it counts as out.
const HYSTERESIS_NS: i64 = 1_000_000;
/// How much closer than the limit outputs without a common moment must come to have one again.
const CLOSER_NS: i64 = 300_000;
/// A refresh this far from where the last ones put it is a new phase, not a wobbling stamp.
const NEW_PHASE_NS: i64 = 1_000_000;
/// A stamp moves its output's phase by one part in so many of its distance from it.
const SETTLE: i64 = 32;
/// The timecodes remembered: more than the pictures any screen holds.
const REMEMBERED: usize = 64;
/// An output that refreshed, or a screen that got a picture, longer ago is not there; a
/// timecode shown again after this long is another picture.
const LIVE_NS: i64 = 1_000_000_000;
/// Refresh periods this close are one rate (60 and 59.94 Hz are 1000 ppm apart).
const ONE_RATE_PPM: i64 = 200;
/// A screen whose last pictures, this many, no other screen got has another sender.
const LONELY: u32 = 120;

/// One box's wall, shared by its screens.
pub struct Wall {
    base: Instant,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The step of the sender's clock, for all screens with a sender in common.
    least: Option<Least>,
    /// The due time given to each recent timecode, and which screen asked first and when.
    due: VecDeque<Given>,
    /// The first refresh each recent timecode was shown in, on any output.
    shown: VecDeque<(i64, i64, Arc<str>)>,
    feeds: BTreeMap<Arc<str>, Feed>,
    outputs: BTreeMap<Arc<str>, Output>,
    /// The last due time was moved out of the outputs' common span.
    moved: bool,
    /// The outputs last had no moment in common ([`State::span`]).
    split: bool,
}

struct Given {
    timecode: i64,
    at: i64,
    due: i64,
    by: Arc<str>,
}

/// What a screen receives.
#[derive(Clone, Copy, Default)]
struct Feed {
    /// Its last picture's arrival (ns).
    at: i64,
    /// How many of its last pictures no other screen got.
    lonely: u32,
    /// Its last picture had no timecode.
    untimed: bool,
    /// Its own sender's step, once it has another one than the rest.
    least: Option<Least>,
}

/// An output as its last refresh left it.
#[derive(Clone, Copy)]
struct Output {
    /// The stamp of its last refresh, for whether it still refreshes (ns).
    seen: i64,
    /// When it refreshed by its [`Output::settled`] phase, and its period (ns).
    at: i64,
    period: i64,
    /// Its last due time was moved out of its own span.
    moved: bool,
}

/// The least arrival minus timecode of this window and the one before (ns).
#[derive(Clone, Copy)]
struct Least {
    since: i64,
    /// The last arrival counted: after a silence the step is measured anew.
    last: i64,
    now: i64,
    before: i64,
    /// Since when every arrival was [`STEP_NS`] late, and the least of them.
    late: Option<(i64, i64)>,
}

impl Least {
    fn new(lag: i64, at: i64) -> Self {
        Self {
            since: at,
            last: at,
            now: lag,
            before: lag,
            late: None,
        }
    }

    fn lag(&self) -> i64 {
        self.now.min(self.before)
    }

    /// With the arrival at `at` of the picture stamped `stamp` counted.
    fn follow(old: Option<Self>, stamp: i64, at: i64) -> Self {
        let lag = at - stamp;
        let Some(l) = old else {
            return Self::new(lag, at);
        };
        if (lag - l.lag()).abs() > NEW_CLOCK_NS || at - l.last > WINDOW_NS {
            return Self::new(lag, at);
        }
        let late = (lag - l.lag() > STEP_NS).then(|| match l.late {
            Some((since, least)) => (since, least.min(lag)),
            None => (at, lag),
        });
        if let Some((since, least)) = late {
            if at - since >= STEP_RUN_NS {
                return Self::new(least, at);
            }
        }
        let (since, now, before) = if at - l.since > WINDOW_NS {
            (at, lag, l.now)
        } else {
            (l.since, l.now.min(lag), l.before)
        };
        Self {
            since,
            last: at,
            now,
            before,
            late,
        }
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

    /// When the picture stamped `timecode` (100 ns units) that arrived `at` on screen `key` is
    /// due: the same for every screen, `reserve` after the least delayed arrival.
    pub fn due(&self, key: &Arc<str>, timecode: i64, at: Instant, reserve: Duration) -> Instant {
        let at = self.ns(at);
        let due = self
            .lock()
            .due(key, timecode, at, reserve.as_nanos() as i64);
        self.base + Duration::from_nanos(due.max(0) as u64)
    }

    /// Output `key` showed the picture stamped `timecode` in its refresh at `at`, which come
    /// `period` apart. `true` when another output showed it in another refresh.
    pub fn shown(&self, key: &Arc<str>, timecode: i64, at: Instant, period: Duration) -> bool {
        let (at, period) = (self.ns(at), period.as_nanos() as i64);
        let mut s = self.lock();
        let old = s.outputs.get(key).copied();
        let output = Output {
            seen: at,
            at: old.map_or(at, |o| o.settled(at, period)),
            period,
            moved: old.is_some_and(|o| o.moved),
        };
        s.outputs.insert(key.clone(), output);
        if stamp_ns(timecode).is_none() {
            return false;
        }
        match s.shown.iter_mut().find(|(t, ..)| *t == timecode) {
            Some((_, first, by)) if (at - *first).abs() >= LIVE_NS => {
                (*first, *by) = (at, key.clone());
                false
            }
            Some((_, first, by)) => by != key && (at - *first).abs() * 2 > period,
            None => {
                remember(&mut s.shown, (timecode, at, key.clone()));
                false
            }
        }
    }

    /// Why screen `key` cannot keep step with the others; `None` while it can.
    pub fn problem(&self, key: &str) -> Option<String> {
        let s = self.lock();
        if s.accompanied(key) {
            if s.feeds.get(key).is_some_and(|f| f.untimed) {
                return Some("its pictures carry no timecode".to_string());
            }
            if s.strays(key) {
                return Some("its pictures match no other screen's (another sender?)".to_string());
            }
        }
        let own = s.outputs.get(key)?;
        let mut others = s
            .outputs
            .iter()
            .filter(|(k, o)| &***k != key && (own.seen - o.seen).abs() < LIVE_NS);
        if let Some((k, _)) = others
            .clone()
            .find(|(_, o)| !one_rate(own.period, o.period))
        {
            return Some(format!("it refreshes at another rate than {k}"));
        }
        (others.next().is_some() && s.span().is_none()).then(|| {
            "the outputs refresh too far apart, or too fast, to change together".to_string()
        })
    }
}

/// A sender's timecode as ns; `None` for none (0, or the SDK's sentinel).
fn stamp_ns(timecode: i64) -> Option<i64> {
    timecode.checked_mul(100).filter(|&t| t > 0)
}

fn one_rate(a: i64, b: i64) -> bool {
    (a - b).abs() * 1_000_000 <= a * ONE_RATE_PPM
}

fn remember<T>(list: &mut VecDeque<T>, entry: T) {
    if list.len() == REMEMBERED {
        list.pop_front();
    }
    list.push_back(entry);
}

/// The part of a period no flip may be due in: around the refreshes of one or more outputs.
#[derive(Clone, Copy)]
struct Span {
    /// The refresh the rest is told against (ns).
    from: i64,
    period: i64,
    /// The first and the last output's refresh after `from`, negative before it.
    first: i64,
    last: i64,
}

impl Span {
    /// `due`, moved past the span when it falls into it. `moved` says whether the last one was,
    /// and then the span reaches [`HYSTERESIS_NS`] further.
    fn clear(self, due: i64, moved: &mut bool) -> i64 {
        let hold = if *moved { HYSTERESIS_NS } else { 0 };
        let start = self.first - BEFORE_NS - hold;
        let len = self.last + AFTER_NS - start;
        let into = (due - self.from - start).rem_euclid(self.period);
        *moved = into < len;
        if *moved {
            due - into + len
        } else {
            due
        }
    }
}

impl Output {
    /// Where the refresh stamped `at` lies by the ones before it: the stamps wobble by up to
    /// 0.67 ms, the refreshes do not.
    fn settled(&self, at: i64, period: i64) -> i64 {
        if period <= 0 || period != self.period || at - self.seen >= LIVE_NS {
            return at;
        }
        let half = period / 2;
        let off = (at - self.at + half).rem_euclid(period) - half;
        if off.abs() >= NEW_PHASE_NS {
            return at;
        }
        at - off + off / SETTLE
    }
}

impl State {
    fn due(&mut self, key: &Arc<str>, timecode: i64, at: i64, reserve: i64) -> i64 {
        let stamp = stamp_ns(timecode);
        let mut feed = self.feeds.get(key).copied().unwrap_or_default();
        (feed.at, feed.untimed) = (at, stamp.is_none());
        let given = self.due.iter().find(|g| g.timecode == timecode);
        let first = given.is_none();
        // from another screen: the same picture
        let given = given
            .filter(|g| g.by != *key)
            .map(|g| (g.at, g.due, g.by.clone()));
        if let Some((.., by)) = &given {
            feed.lonely = 0;
            if let Some(f) = self.feeds.get_mut(by) {
                f.lonely = 0;
            }
        } else if first && stamp.is_some() {
            feed.lonely = feed.lonely.saturating_add(1);
        }
        self.feeds.insert(key.clone(), feed);
        let due = match given {
            Some((asked, due, _)) if at - asked < GIVEN_NS => due,
            _ => {
                let mut due = at + reserve;
                if let Some(stamp) = stamp {
                    let least = if self.strays(key) {
                        let least = Least::follow(feed.least, stamp, at);
                        feed.least = Some(least);
                        self.feeds.insert(key.clone(), feed);
                        least
                    } else {
                        *self.least.insert(Least::follow(self.least, stamp, at))
                    };
                    // a timecode that comes again has only its arrival, as one without
                    if first {
                        due = stamp + least.lag() + reserve;
                    }
                }
                if let Some(span) = self.span() {
                    due = span.clear(due, &mut self.moved);
                }
                if stamp.is_some() {
                    self.due.retain(|g| g.timecode != timecode);
                    let by = key.clone();
                    let given = Given {
                        timecode,
                        at,
                        due,
                        by,
                    };
                    remember(&mut self.due, given);
                }
                due
            }
        };
        let split = self.span().is_none();
        // before the first refresh nothing is known of the outputs
        self.split = split && !self.outputs.is_empty();
        if !split {
            return due;
        }
        // no moment is clear of every output: this one at least misses none of its own
        match self.outputs.get_mut(key) {
            Some(o) if o.period > 0 => {
                let own = Span {
                    from: o.at,
                    period: o.period,
                    first: 0,
                    last: 0,
                };
                own.clear(due, &mut o.moved)
            }
            _ => due,
        }
    }

    /// Another screen gets pictures too.
    fn accompanied(&self, key: &str) -> bool {
        let Some(own) = self.feeds.get(key) else {
            return false;
        };
        let live = |f: &Feed| (own.at - f.at).abs() < LIVE_NS;
        self.feeds.iter().any(|(k, f)| &**k != key && live(f))
    }

    /// Screen `key` has another sender than the rest.
    fn strays(&self, key: &str) -> bool {
        self.accompanied(key) && self.feeds.get(key).is_some_and(|f| f.lonely >= LONELY)
    }

    /// The span around the refreshes of every output that shows pictures now; `None` when their
    /// rates differ or they lie too far over the period, so no moment is clear of all.
    fn span(&self) -> Option<Span> {
        let newest = self.outputs.values().map(|o| o.seen).max()?;
        let live = || self.outputs.values().filter(|o| newest - o.seen < LIVE_NS);
        let Output {
            at: from, period, ..
        } = *live().next()?;
        if period <= 0 || live().any(|o| !one_rate(period, o.period)) {
            return None;
        }
        let half = period / 2;
        let phase = |o: &Output| (o.at - from + half).rem_euclid(period) - half;
        let (first, last) = (live().map(phase).min()?, live().map(phase).max()?);
        // once they have none, they must come clearly closer to have one again
        let together = (half - HALF_LESS_NS).min(period - BEFORE_NS - AFTER_NS - HYSTERESIS_NS);
        let limit = together - if self.split { CLOSER_NS } else { 0 };
        let clear = last - first <= limit;
        clear.then_some(Span {
            from,
            period,
            first,
            last,
        })
    }
}

/// A screen's place in the wall: its key, and its config, which says whether it is in one.
pub struct Seat {
    pub wall: Arc<Wall>,
    pub key: Arc<str>,
    pub config: watch::Receiver<ScreenConfig>,
}

impl Seat {
    /// The wall's reserve; `None` = the screen plays alone.
    pub fn reserve(&self) -> Option<Duration> {
        let ms = self.config.borrow().video.wall_reserve_ms?;
        Some(Duration::from_millis(ms.into()))
    }

    /// When the wall shows the screen's picture stamped `timecode` that arrived `at`; `None` =
    /// on no screen.
    pub fn due(
        &self,
        timecode: i64,
        at: Instant,
        reserve: Duration,
        _counters: &Counters,
    ) -> Option<Instant> {
        Some(self.wall.due(&self.key, timecode, at, reserve))
    }

    /// Why the screen cannot keep step with its wall.
    pub fn problem(&self) -> Option<String> {
        self.wall.problem(&self.key)
    }
}

#[cfg(test)]
#[path = "wall_tests.rs"]
mod tests;
