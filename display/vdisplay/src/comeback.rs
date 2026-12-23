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

use crate::draw::{draw_frame_rows, ColumnMaps, OutFormat, Picture, FOURCC_UYVY};
use crate::present::Fade;

/// A source without a picture this long is lost. Over the gaps in play (0.43 s, vstack#51) and
/// over the one picture a second some senders give a still.
pub const LOST: Duration = Duration::from_secs(2);
/// How long the fade takes.
pub const FADE: Duration = Duration::from_secs(1);
/// The live picture's whole share in a mix.
pub const WHOLE: u16 = 256;

/// The lost screens that show one picture together, by key.
#[derive(Default)]
pub struct Returns(Mutex<BTreeMap<Arc<str>, Away>>);

#[derive(Default)]
struct Away {
    /// Its first picture's due time since the loss.
    back: Option<Instant>,
    good: bool,
    /// When its fade began.
    began: Option<Instant>,
}

impl Returns {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<Arc<str>, Away>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Screen `key` gets no pictures.
    fn lost(&self, key: &Arc<str>) {
        self.lock().insert(key.clone(), Away::default());
    }

    /// Screen `key` plays again, or is gone.
    fn done(&self, key: &str) {
        self.lock().remove(key);
    }

    /// The lost screen `key` has a picture due at `due`: when its fade began, `None` = it waits.
    fn picture(&self, key: &Arc<str>, due: Instant, good: bool, wait: Duration) -> Option<Instant> {
        let mut all = self.lock();
        let own = all.entry(key.clone()).or_default();
        if own.began.is_some() {
            return own.began;
        }
        own.back.get_or_insert(due);
        own.good |= good;
        let waiting = || all.values().filter(|a| a.began.is_none());
        let first = waiting().filter_map(|a| a.back).min().unwrap_or(due);
        let ready = waiting().all(|a| a.back.is_some()) && waiting().any(|a| a.good);
        if !ready && due.saturating_duration_since(first) < wait {
            return None;
        }
        for a in all.values_mut().filter(|a| a.began.is_none()) {
            a.began = a.back.and(Some(due));
        }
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

/// One open output's view of its source.
pub struct Comeback {
    returns: Arc<Returns>,
    key: Arc<str>,
    /// The last picture's arrival, once there was one.
    last: Option<Instant>,
    away: bool,
}

impl Comeback {
    pub fn new(returns: Arc<Returns>, key: Arc<str>) -> Self {
        Self {
            returns,
            key,
            last: None,
            away: false,
        }
    }

    /// `true` once per loss: no picture came for [`LOST`] until `now`. The one on the screen is
    /// to be kept.
    pub fn lost(&mut self, now: Instant) -> bool {
        let quiet = self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) >= LOST);
        if quiet {
            self.last = None;
            self.away = true;
            self.returns.lost(&self.key);
        }
        quiet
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
        let Some(began) = self.returns.picture(&self.key, due, good(), wait) else {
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
        self.returns.done(&self.key);
        Step::Show
    }
}

impl Drop for Comeback {
    fn drop(&mut self) {
        self.returns.done(&self.key);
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
                px[1]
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

/// The rows `rows` of a frame in `fourcc`, drawn as [`draw_frame_rows`] does and mixed over the
/// kept picture of `fade` into `dst`, whose size is `(width, height, pitch)`. With a kept picture
/// of another size the live one is drawn as it is.
#[allow(clippy::too_many_arguments)]
pub fn draw_mixed_rows(
    fourcc: u32,
    src: Picture<'_>,
    out: OutFormat,
    dst: &mut [u8],
    (width, height, pitch): (usize, usize, usize),
    maps: &mut ColumnMaps,
    rows: Range<usize>,
    fade: &mut Fade,
) -> bool {
    if fade.kept.len() != dst.len() {
        return draw_frame_rows(fourcc, src, out, dst, width, height, pitch, maps, rows);
    }
    fade.live.resize(dst.len(), 0);
    let bytes = rows.start * pitch..(rows.end * pitch).min(dst.len());
    let live = &mut fade.live;
    if !draw_frame_rows(fourcc, src, out, live, width, height, pitch, maps, rows) {
        return false;
    }
    let part = bytes.clone();
    mix(
        &fade.kept[part.clone()],
        &live[part],
        fade.share,
        &mut dst[bytes],
    );
    true
}

#[cfg(test)]
#[path = "comeback_tests.rs"]
mod tests;
