//! The way back of a lost source (vstack#148, owner 23.12.2026): the last picture stays on the
//! screen (vstack#79), and when pictures come again they are left out until one is not black, at
//! the longest [`ScreenConfig`]'s `video.return_wait_s`; then the live picture is faded in over
//! the kept one.
//!
//! - [`Returns`] decides when the fade begins, for the screens of a wall together: when each lost
//!   one has pictures again and one of them is not black (one output may be black by design), or
//!   when the wait is over.
//! - [`Comeback`] is one screen's drawer's part: it sees the loss, keeps the picture on the screen
//!   and says what to do with each new one. Its fade goes by the pictures' due times, which a
//!   wall's screens have in common, so they show the same step in the same refresh.
//!
//! [`ScreenConfig`]: vdisplay_config::ScreenConfig

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::draw::{Picture, FOURCC_UYVY};
use crate::present::Fade;

/// A source without a picture this long is lost. Over the gaps in play (0.43 s, vstack#51) and
/// over the one picture a second some senders give a still.
pub const LOST: Duration = Duration::from_secs(2);
/// How long the fade takes.
pub const FADE: Duration = Duration::from_secs(1);
/// With no new picture for [`STILL`] the fade goes on with the last one, a step each
/// [`STILL_STEP`]: a sender may give a still only once.
const STILL: Duration = Duration::from_millis(100);
const STILL_STEP: Duration = Duration::from_millis(40);
/// The live picture's whole share in a mix.
pub const WHOLE: u16 = 256;

/// The lost screens that show one picture together, by key.
#[derive(Default)]
pub struct Returns(Mutex<Lost>);

#[derive(Default)]
struct Lost {
    away: BTreeMap<Arc<str>, Away>,
    /// When the last fade began.
    began: Option<Instant>,
}

#[derive(Default)]
struct Away {
    /// Its first picture's due time since the loss.
    back: Option<Instant>,
    good: bool,
    /// When its fade began.
    began: Option<Instant>,
}

impl Returns {
    fn lock(&self) -> std::sync::MutexGuard<'_, Lost> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Screen `key` gets no pictures.
    fn lost(&self, key: &Arc<str>) {
        self.lock().away.insert(key.clone(), Away::default());
    }

    /// Screen `key` plays again, or is gone.
    fn done(&self, key: &str) {
        self.lock().away.remove(key);
    }

    /// The lost screen `key` got a picture worth showing.
    fn good(&self, key: &str) -> bool {
        self.lock().away.get(key).is_some_and(|a| a.good)
    }

    /// The lost screen `key` has a picture due at `due`: when its fade began, `None` = it waits.
    fn picture(&self, key: &Arc<str>, due: Instant, good: bool, wait: Duration) -> Option<Instant> {
        let mut lost = self.lock();
        let last = lost.began;
        let own = lost.away.entry(key.clone()).or_default();
        if own.began.is_some() {
            return own.began;
        }
        if own.back.is_none() {
            own.back = Some(due);
            // the others began just before this one was seen to be lost: it goes with them
            let near = |t: &Instant| due.max(*t) - due.min(*t) < FADE;
            own.began = last.filter(near);
            if own.began.is_some() {
                return own.began;
            }
        }
        own.good |= good;
        let waiting = || lost.away.values().filter(|a| a.began.is_none());
        let first = waiting().filter_map(|a| a.back).min().unwrap_or(due);
        let ready = waiting().all(|a| a.back.is_some()) && waiting().any(|a| a.good);
        if !ready && due.saturating_duration_since(first) < wait {
            return None;
        }
        for a in lost.away.values_mut().filter(|a| a.began.is_none()) {
            a.began = a.back.and(Some(due));
        }
        lost.began = Some(due);
        Some(due)
    }
}

/// What to do with a picture that arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Show,
    /// The kept picture stays.
    LeaveOut,
    /// Show it mixed over the kept one, its share of [`WHOLE`].
    Mix(u16),
}

/// The last picture of a screen that is on its way back.
#[derive(Clone, Copy)]
struct Came {
    at: Instant,
    /// How long after its arrival it was due.
    lead: Duration,
    wait: Duration,
}

/// One open output's view of its source.
#[derive(Default)]
pub struct Comeback {
    /// The screens it was lost with, and its key among them.
    with: (Arc<Returns>, Arc<str>),
    /// The last picture's arrival, once there was one.
    last: Option<Instant>,
    away: bool,
    /// Since the loss.
    came: Option<Came>,
    /// Its last pictures were left out.
    waits: bool,
}

impl Comeback {
    /// `true` once per loss: no picture came for [`LOST`] until `now`. The one on the screen is
    /// to be kept. A good picture that still waits for the others of its wall is not given up.
    /// `with` names the screens it comes back with.
    pub fn lost(&mut self, now: Instant, with: impl FnOnce() -> (Arc<Returns>, Arc<str>)) -> bool {
        let quiet = self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) >= LOST);
        if !quiet || self.away && self.with.0.good(&self.with.1) {
            return false;
        }
        self.last = None;
        self.came = None;
        self.away = true;
        self.waits = false;
        self.with.0.done(&self.with.1);
        self.with = with();
        self.with.0.lost(&self.with.1);
        true
    }

    /// What the log says after `step`: when the screen begins to wait, and when that is over.
    pub fn news(&mut self, step: Step) -> Option<&'static str> {
        let waits = step == Step::LeaveOut;
        if std::mem::replace(&mut self.waits, waits) == waits {
            return None;
        }
        Some(if waits {
            "waiting for a picture that is not black"
        } else {
            "its picture is shown"
        })
    }

    /// How soon [`Self::still`] is to be asked when no picture comes.
    pub fn pause(&self) -> Duration {
        self.came.map_or(Duration::from_millis(200), |_| STILL_STEP)
    }

    /// The picture that arrived `at` is due at `due`; `good` says whether it is worth showing.
    /// `wait` is the longest wait for such a one, `None` = none, each is shown as it comes.
    pub fn step(
        &mut self,
        at: Instant,
        due: Instant,
        wait: Option<Duration>,
        good: impl FnOnce() -> bool,
    ) -> Step {
        self.last = Some(at);
        if !self.away {
            return Step::Show;
        }
        let Some(wait) = wait else {
            return self.play();
        };
        let lead = due.saturating_duration_since(at);
        self.came = Some(Came { at, lead, wait });
        self.at(due, good(), wait)
    }

    /// No new picture came until `now`, as from a sender that sends a still once: what to do with
    /// the last one, and how long after `now` it is due. `Mix(WHOLE)` ends the fade.
    pub fn still(&mut self, now: Instant) -> Option<(Step, Duration)> {
        let came = self.came?;
        if now.saturating_duration_since(came.at) < STILL {
            return None;
        }
        match self.at(now + came.lead, false, came.wait) {
            Step::LeaveOut => None,
            Step::Show => Some((Step::Mix(WHOLE), came.lead)),
            step => Some((step, came.lead)),
        }
    }

    fn at(&mut self, due: Instant, good: bool, wait: Duration) -> Step {
        let Some(began) = self.with.0.picture(&self.with.1, due, good, wait) else {
            return Step::LeaveOut;
        };
        let since = due.saturating_duration_since(began);
        if since >= FADE {
            return self.play();
        }
        Step::Mix((since.as_nanos() * u128::from(WHOLE) / FADE.as_nanos()) as u16)
    }

    fn play(&mut self) -> Step {
        self.away = false;
        self.came = None;
        self.with.0.done(&self.with.1);
        Step::Show
    }
}

impl Drop for Comeback {
    fn drop(&mut self) {
        self.with.0.done(&self.with.1);
    }
}

/// Every so many rows and pixel pairs one is looked at.
const ROWS: usize = 8;
const PAIRS: usize = 8;
/// Brighter than this is no black, limited (16) or full range, with a codec's noise on it.
const BLACK: u8 = 32;
/// A picture is black with fewer brighter pixels than one in so many: a cursor or a clock in a
/// corner is no picture.
const FEW: usize = 500;

/// Nothing is to be seen on `pic`.
pub fn is_black(fourcc: u32, pic: Picture<'_>) -> bool {
    let bpp = if fourcc == FOURCC_UYVY { 2 } else { 4 };
    let (mut seen, mut bright) = (0usize, 0usize);
    for row in pic
        .data
        .chunks(pic.stride.max(1))
        .take(pic.height)
        .step_by(ROWS)
    {
        let row = &row[..row.len().min(pic.width * bpp)];
        for px in row.as_chunks::<4>().0.iter().step_by(PAIRS * bpp / 2) {
            let light = if bpp == 2 {
                // a full blue is as dark as black, but has a colour
                let colour = px[0].abs_diff(128).max(px[2].abs_diff(128));
                px[1].max(colour)
            } else {
                px[0].max(px[1]).max(px[2])
            };
            seen += 1;
            bright += usize::from(light > BLACK);
        }
    }
    bright * FEW < seen.max(1)
}

/// `live` mixed over `kept` into `out`, byte by byte (right for RGB and for YUV alike), with
/// `share` of [`WHOLE`] for the live one.
pub fn mix(kept: &[u8], live: &[u8], share: u16, out: &mut [u8]) {
    let share = share.min(WHOLE);
    for ((o, &k), &l) in out.iter_mut().zip(kept).zip(live) {
        *o = ((u16::from(k) * (WHOLE - share) + u16::from(l) * share) >> 8) as u8;
    }
}

/// The output rows `rows` of `pitch` bytes of `fade`'s mix into `dst`. With a kept picture of
/// another size the live one is copied as it is; `false` = there is no live one.
pub fn mix_rows(fade: &Fade, dst: &mut [u8], pitch: usize, rows: Range<usize>) -> bool {
    if fade.live.len() != dst.len() {
        return false;
    }
    let bytes = rows.start * pitch..(rows.end * pitch).min(dst.len());
    let (live, dst) = (&fade.live[bytes.clone()], &mut dst[bytes.clone()]);
    if fade.kept.len() == fade.live.len() {
        mix(&fade.kept[bytes], live, fade.share, dst);
    } else {
        dst.copy_from_slice(live);
    }
    true
}

#[cfg(test)]
#[path = "comeback_tests.rs"]
mod tests;
