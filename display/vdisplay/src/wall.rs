//! The screens of one wall in step (vstack#130): one sender's pictures, cut for several outputs
//! of this box, change on all of them in the same refresh.
//!
//! - A picture's timecode is here the moment its sender handed it to NDI: Resolume counts the
//!   timecodes themselves from another start on each output (23.12.2026). It hands the outputs'
//!   cuts of one picture over within a few ms, so one that near is the same picture
//!   ([`State::same`]), and the first screen's timecode goes for all.
//! - It is due at that moment on this box's clock, plus the reserve. The step between the two
//!   clocks is the least delayed arrival of the last seconds, one for all screens, and the first
//!   screen that asks sets a picture's due time for the others. No clock is touched.
//! - The outputs refresh at one rate, a constant part of a period apart. A due time between
//!   the first and the last of them would show on some a refresh earlier than on others, so it
//!   is moved past the last one. As the sender's clock drifts through a whole period this
//!   repeats or leaves out one picture, on every output at once.
//! - Two pictures of one screen due in one refresh (a sender whose timecodes are uneven) are both
//!   shown: the second takes the next refresh, one later than its own at most, while the sender
//!   leaves some free. From one that fills them all it is left out, on every output.
//! - Where no moment is clear of all outputs (two rates, or refreshes far apart), each output
//!   keeps its pictures clear of its own refresh, and the status says why they are not in step.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use vdisplay_config::ScreenConfig;

use crate::comeback::Returns;
use crate::counters::{Counters, Lost};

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
/// Two outputs' pictures handed to NDI closer together than this are one picture of the sender
/// (100 ns units): Arena hands its three over within 5 ms, and draws the next after 16.7.
const SAME_100NS: u64 = 80_000;
/// The other screens get a picture this soon after the first: later the same timecode is another
/// picture's, of a sender whose clock was set back.
const GIVEN_NS: i64 = 100_000_000;
/// How long after the last output's refresh a flip surely goes to the next one: the card's stamps
/// of one output's refreshes lie up to 0.67 ms (its blank lines) off a constant period.
const AFTER_NS: i64 = 1_500_000;
/// How much less than half a period the outputs' refreshes may lie apart: past the half, the
/// refresh of one would belong to the next of another.
const HALF_LESS_NS: i64 = 2_000_000;
/// What a due time must move back out of the span for before it counts as out: it goes by the
/// screen that asks first, and Arena hands a picture to its outputs up to 5 ms apart. With 1 ms an
/// even sender lost a picture each time the due time went to and fro (wall_sim_tests.rs).
const HYSTERESIS_NS: i64 = 4_800_000;
/// The least of it, where the outputs' refreshes leave less, and the part of a period it leaves.
const HYSTERESIS_LEAST_NS: i64 = 1_000_000;
/// How much closer than the limit outputs without a common moment must come to have one again.
const CLOSER_NS: i64 = 300_000;
/// A refresh this far from where the last ones put it is a new phase, not a wobbling stamp.
const NEW_PHASE_NS: i64 = 1_000_000;
/// A stamp moves its output's phase by one part in so many of its distance from it.
const SETTLE: i64 = 32;
/// How long after a refresh its sender left free a screen may expect another one: 54 pictures a
/// second leave one free every 170 ms.
const FREE_NS: i64 = 1_000_000_000;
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
    /// The way back of its screens' source: they fade in together.
    pub returns: Arc<Returns>,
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
    fate: Fate,
    by: Arc<str>,
    /// Another screen got it too.
    met: bool,
}

/// What became of a picture whose refresh has one already.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// Nothing: its refresh is its own.
    Own,
    /// It shows in the next one.
    Later,
    /// It shows on no screen: the next one would be taken too.
    LeftOut,
}

/// A screen's last picture: its timecode (ns), the refresh its due time gave it, and the last
/// one a picture was given, both by [`Span::refresh`].
#[derive(Clone, Copy)]
struct Placed {
    stamp: i64,
    own: i64,
    taken: i64,
}

/// What a screen receives.
#[derive(Clone, Copy, Default)]
struct Feed {
    /// Its last picture's arrival (ns).
    at: i64,
    /// How many of its last pictures no other screen got.
    lonely: u32,
    /// How many of all its pictures no other screen got.
    alone: u64,
    /// The stamp its last picture went by.
    had: i64,
    /// Its last picture had no timecode.
    untimed: bool,
    /// Its last picture with one, while the outputs have a common span.
    placed: Option<Placed>,
    /// When a picture last came that left a refresh free before it. From a sender a little
    /// faster than the outputs whose timecodes wobble (61 a second), such gaps come and go, and
    /// the delay moves by one refresh with them.
    free: Option<i64>,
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
            returns: Arc::default(),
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
    /// due: the same for every screen, `reserve` after the least delayed arrival, or a refresh
    /// later where that one is taken. The last is the stamp every screen knows it by.
    pub fn place(
        &self,
        key: &Arc<str>,
        timecode: i64,
        at: Instant,
        reserve: Duration,
    ) -> (Instant, Fate, i64) {
        let at = self.ns(at);
        let reserve = reserve.as_nanos() as i64;
        let mut state = self.lock();
        let timecode = state.same(key, timecode, at, reserve);
        let (due, fate) = state.due(key, timecode, at, reserve);
        let due = self.base + Duration::from_nanos(due.max(0) as u64);
        (due, fate, timecode)
    }

    /// How many of screen `key`'s pictures no other screen got: the screens keep step only by
    /// the timecodes they share.
    pub fn alone(&self, key: &str) -> u64 {
        self.lock().feeds.get(key).map_or(0, |f| f.alone)
    }

    #[cfg(test)]
    fn due(&self, key: &Arc<str>, timecode: i64, at: Instant, reserve: Duration) -> Instant {
        self.place(key, timecode, at, reserve).0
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

/// A sender's timecode or timestamp as ns; `None` for none (0, or the SDK's sentinel).
pub(crate) fn stamp_ns(timecode: i64) -> Option<i64> {
    timecode.checked_mul(100).filter(|&t| t > 0)
}

fn one_rate(a: i64, b: i64) -> bool {
    (a - b).abs() * 1_000_000 <= a * ONE_RATE_PPM
}

/// Gives back the oldest entry when it had to go.
fn remember<T>(list: &mut VecDeque<T>, entry: T) -> Option<T> {
    let full = list.len() == REMEMBERED;
    let old = full.then(|| list.pop_front()).flatten();
    list.push_back(entry);
    old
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
    /// The refresh after which a picture due at `due` waits for its own, by when it began on the
    /// output the rest is told against. No picture is due near the last output's refresh, so a
    /// due time given while the phases lay a little different still counts for the same one.
    fn refresh(self, due: i64) -> i64 {
        let after = self.from + self.last;
        self.from + (due - after).div_euclid(self.period) * self.period
    }

    /// How many refreshes `b` is after `a`; both wobble with the card's stamps.
    fn steps(self, a: i64, b: i64) -> i64 {
        (b - a + self.period / 2).div_euclid(self.period)
    }

    /// `due`, moved past the span when it falls into it. `moved` says whether the last one was,
    /// and then the span reaches up to [`HYSTERESIS_NS`] further.
    fn clear(self, due: i64, moved: &mut bool) -> i64 {
        let clear = self.period - (self.last + AFTER_NS - self.first + BEFORE_NS);
        let most = (clear - HYSTERESIS_LEAST_NS).max(HYSTERESIS_LEAST_NS);
        let hold = if *moved { HYSTERESIS_NS.min(most) } else { 0 };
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

impl Feed {
    /// What becomes of the picture stamped `stamp` that is due for the refresh at `own` and
    /// arrived `at`, by the one before it.
    fn fate(&self, stamp: i64, span: Span, own: i64, at: i64) -> Fate {
        let Some(last) = self.placed.filter(|l| l.stamp < stamp) else {
            return Fate::Own;
        };
        match span.steps(last.taken, own) {
            0 if self.free.is_some_and(|t| at - t < FREE_NS) => Fate::Later,
            0 | -1 => Fate::LeftOut,
            // the due times went back by more than one refresh: another step of the clocks
            _ => Fate::Own,
        }
    }

    /// The picture stamped `stamp` that arrived `at` is due at `due`.
    fn place(&mut self, stamp: i64, span: Option<Span>, due: i64, fate: Fate, at: i64) {
        let Some(span) = span else {
            self.placed = None;
            return;
        };
        let last = self
            .placed
            .filter(|l| (l.stamp - stamp).abs() < NEW_CLOCK_NS);
        if last.is_some_and(|l| l.stamp >= stamp) {
            // one that came out of turn
            return;
        }
        let taken = span.refresh(due);
        let own = match fate {
            Fate::Later => taken - span.period,
            _ => taken,
        };
        if last.is_some_and(|l| span.steps(l.own, own) > 1) {
            self.free = Some(at);
        }
        let taken = match (fate, last) {
            (Fate::LeftOut, Some(l)) => l.taken,
            _ => taken,
        };
        self.placed = Some(Placed { stamp, own, taken });
    }
}

impl State {
    /// The stamp another screen gave the picture that arrived `at` on `key` stamped `timecode`:
    /// the same one, or the first within [`SAME_100NS`] this screen has not had. One that came
    /// longer than `reserve` ago is another sender's, whose due time would be past. Else its own.
    fn same(&self, key: &Arc<str>, timecode: i64, at: i64, reserve: i64) -> i64 {
        let had = self.feeds.get(key).map_or(0, |f| f.had);
        let near = |g: &&Given| {
            let off = g.timecode.abs_diff(timecode);
            g.by != *key && g.timecode > had && at - g.at <= reserve && off < SAME_100NS
        };
        let given = || self.due.iter().filter(near);
        if given().any(|g| g.timecode == timecode) {
            return timecode;
        }
        given().map(|g| g.timecode).min().unwrap_or(timecode)
    }

    fn due(&mut self, key: &Arc<str>, timecode: i64, at: i64, reserve: i64) -> (i64, Fate) {
        let stamp = stamp_ns(timecode);
        let mut feed = self.feeds.get(key).copied().unwrap_or_default();
        (feed.at, feed.untimed, feed.had) = (at, stamp.is_none(), timecode);
        let given = self.due.iter_mut().find(|g| g.timecode == timecode);
        let first = given.is_none();
        // from another screen: the same picture
        let given = given.filter(|g| g.by != *key).map(|g| {
            g.met = true;
            (g.at, (g.due, g.fate), g.by.clone())
        });
        if let Some((.., by)) = &given {
            feed.lonely = 0;
            if let Some(f) = self.feeds.get_mut(by) {
                f.lonely = 0;
            }
        } else if first && stamp.is_some() {
            feed.lonely = feed.lonely.saturating_add(1);
        }
        self.feeds.insert(key.clone(), feed);
        let (due, fate) = match given {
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
                let mut fate = Fate::Own;
                if let Some(span) = self.span() {
                    due = span.clear(due, &mut self.moved);
                    if let Some(stamp) = stamp.filter(|_| first) {
                        fate = feed.fate(stamp, span, span.refresh(due), at);
                    }
                    if fate == Fate::Later {
                        due += span.period;
                    }
                }
                if stamp.is_some() {
                    self.due.retain(|g| g.timecode != timecode);
                    let by = key.clone();
                    let given = Given {
                        timecode,
                        at,
                        due,
                        fate,
                        by,
                        met: false,
                    };
                    let old = remember(&mut self.due, given).filter(|g| !g.met);
                    if let Some(f) = old.and_then(|g| self.feeds.get_mut(&g.by)) {
                        f.alone += 1;
                    }
                }
                (due, fate)
            }
        };
        let span = self.span();
        if let (Some(feed), Some(stamp)) = (self.feeds.get_mut(key), stamp) {
            feed.place(stamp, span, due, fate, at);
        }
        let split = span.is_none();
        // before the first refresh nothing is known of the outputs
        self.split = split && !self.outputs.is_empty();
        if !split {
            return (due, fate);
        }
        // no moment is clear of every output: this one at least misses none of its own
        let due = match self.outputs.get_mut(key) {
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
        };
        (due, fate)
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
        let together =
            (half - HALF_LESS_NS).min(period - BEFORE_NS - AFTER_NS - HYSTERESIS_LEAST_NS);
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

    /// The longest wait for a picture that is not black after a loss; `None` = none.
    pub fn return_wait(&self) -> Option<Duration> {
        let s = self.config.borrow().video.return_wait_s?;
        Some(Duration::from_secs(s.into()))
    }

    /// When the wall shows the screen's picture stamped `timecode` that arrived `at`, and the stamp
    /// it goes by on every screen; `None` = on no screen (counted lost).
    pub fn due(
        &self,
        timecode: i64,
        at: Instant,
        reserve: Duration,
        counters: &Counters,
    ) -> Option<(Instant, i64)> {
        let (due, fate, stamp) = self.wall.place(&self.key, timecode, at, reserve);
        let alone = self.wall.alone(&self.key);
        counters.wall_alone.store(alone, Ordering::Relaxed);
        match fate {
            Fate::Own => {}
            Fate::Later => Counters::add(&counters.wall_later, 1),
            Fate::LeftOut => {
                counters.lose(Lost::NoRefresh, 1);
                return None;
            }
        }
        Some((due, stamp))
    }

    /// Why the screen cannot keep step with its wall.
    pub fn problem(&self) -> Option<String> {
        self.wall.problem(&self.key)
    }
}

#[cfg(test)]
#[path = "wall_tests.rs"]
mod tests;
