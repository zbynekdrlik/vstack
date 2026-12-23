//! vstack#145 — the A/V offset with the test picture's own wait taken out, reported by
//! `recording-verdict` beside today's value in `all_cambox_av_sync`, never judged.
//!
//! cam2's display runs on its own clock (16.85 ppm fast on 23.12.2026), and every camera takes that
//! HDMI signal, so a picture reaches a camera at a fixed time after its flip and then waits for the
//! next slot of the 60 Hz genlock grid. That wait walks from 0 to one refresh, so today's
//! `video - audio` walks with it: 16.7 ms in about 16.5 minutes, with a step at the end.
//!
//! Here both sides are delays from a real instant on cam2's clock:
//! - the picture: its time in the recording minus its `flip_ts_ns`, minus the wait;
//! - the sound: the marker's time in the recording minus its `emit_ts_ns`.
//!
//! The flip time alone does not do it: it takes out the marker's place between two flips, the wait
//! stays. Today's value holds the wait minus that place, and both average half a refresh, so over a
//! whole beat the two values agree.
//!
//! Not in here: where the recording file puts its sound against its picture. That differs between
//! recordings (vstack#145, the design comment) and the file does not show it.

use std::collections::HashMap;

/// One refresh of the genlock grid, ms.
const GRID_MS: f64 = 1000.0 / 60.0;
const GRID_NS: f64 = 1e9 / 60.0;

/// The flip's phase on the wall-clock 60 Hz grid at which the wait is 0: a flip just after it misses
/// the slot and waits a whole refresh. Read from the one step in the release test of 22.12.2026 (at
/// 15.21 ms, 16.66 ms within one frame); it follows the capture path's fixed 17.0 ms.
const WRAP_PHASE_MS: f64 = 15.2;

/// This close to [`WRAP_PHASE_MS`] a picture may be on either side of the step (the capture's slot
/// tracker has a margin of its own), so the rest of the recording decides. Further away a jump of a
/// whole refresh is real and stays visible.
const WRAP_MARGIN_MS: f64 = 2.0;

/// A marker's number is paired with the shown number nearest to it, at most this far away. A 30 fps
/// recording shows every second number.
const MAX_TICK_DISTANCE: u32 = 4;

/// The wait (ms) of a picture flipped at `flip_ts_ns`, in `0..GRID_MS`.
fn slot_wait_ms(flip_ts_ns: i64) -> f64 {
    let phase_ms = (flip_ts_ns as f64).rem_euclid(GRID_NS) / 1e6;
    (WRAP_PHASE_MS - phase_ms).rem_euclid(GRID_MS)
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

/// Each shown number's delay from its flip to its place in the recording, without the wait.
#[derive(Debug, Clone, PartialEq)]
pub struct PictureDelays {
    /// Delays count from this instant of cam2's clock, so they stay small numbers.
    base_ns: i64,
    delay_ms: HashMap<u32, f64>,
    /// The wait taken off the first and the last shown number (ms).
    pub first_wait_ms: f64,
    pub last_wait_ms: f64,
}

impl PictureDelays {
    /// `ticks` are the whole recording's `(number, video time s)` in rising order
    /// (`av_window::window_ticks`), `flips` the painter's `number -> flip_ts_ns`. `None` when the
    /// painter's log holds none of the shown numbers.
    pub fn new(ticks: &[(u32, f64)], flips: &HashMap<u32, i64>) -> Option<PictureDelays> {
        let shown: Vec<(u32, f64, i64)> = ticks
            .iter()
            .filter_map(|&(t, v)| flips.get(&t).map(|&f| (t, v, f)))
            .collect();
        let base_ns = shown.first()?.2;
        // (number, wait, delay without it, too close to the step to trust the side)
        let raw: Vec<(u32, f64, f64, bool)> = shown
            .iter()
            .map(|&(t, v, flip)| {
                let wait = slot_wait_ms(flip);
                let delay = v * 1000.0 - (flip - base_ns) as f64 / 1e6 - wait;
                (t, wait, delay, wait.min(GRID_MS - wait) < WRAP_MARGIN_MS)
            })
            .collect();
        let sure = median(raw.iter().filter(|r| !r.3).map(|r| r.2).collect());
        let settled: Vec<(u32, f64, f64)> = raw
            .into_iter()
            .map(|(t, wait, delay, near_step)| match sure {
                Some(level) if near_step => {
                    let whole = ((delay - level) / GRID_MS).round().clamp(-1.0, 1.0) * GRID_MS;
                    (t, wait + whole, delay - whole)
                }
                _ => (t, wait, delay),
            })
            .collect();
        Some(PictureDelays {
            base_ns,
            first_wait_ms: settled.first()?.1,
            last_wait_ms: settled.last()?.1,
            delay_ms: settled.into_iter().map(|(t, _, d)| (t, d)).collect(),
        })
    }

    /// The corrected `video - audio` candidates (ms) of the markers whose number lies inside
    /// `ticks` (one window's numbers, or the whole recording's), each with its number and its time
    /// in the recording: the shape `qpsk_marker::dedupe_same_fid_candidates` takes. A wrong lap of
    /// the marker's index scatters by whole laps, as in `qpsk_marker::av_offset_candidates`.
    pub fn candidates(
        &self,
        emit_log: &[(u8, u32, i64)],
        audio: &[(f64, u8)],
        ticks: &[(u32, f64)],
    ) -> Vec<(f64, u32, f64)> {
        let mut by_index: HashMap<u8, Vec<(f64, u32, i64)>> = HashMap::new();
        for &(index, number, emit_ns) in emit_log {
            if let Some(picture) = self.near(ticks, number) {
                let row = (picture, number, emit_ns);
                by_index.entry(index).or_default().push(row);
            }
        }
        let mut out = Vec::new();
        for &(ts, index) in audio {
            for &(picture, number, emit_ns) in by_index.get(&index).into_iter().flatten() {
                let sound = ts * 1000.0 - (emit_ns - self.base_ns) as f64 / 1e6;
                out.push((picture - sound, number, ts));
            }
        }
        out
    }

    /// The delay of the shown number nearest to `number`, never past the ends of `ticks`.
    fn near(&self, ticks: &[(u32, f64)], number: u32) -> Option<f64> {
        let after = ticks.partition_point(|&(t, _)| t < number);
        let above = ticks.get(after)?.0;
        let shown = match after.checked_sub(1).map(|i| ticks[i].0) {
            Some(below) if number - below < above - number => below,
            None if above != number => return None,
            _ => above,
        };
        if shown.abs_diff(number) > MAX_TICK_DISTANCE {
            return None;
        }
        self.delay_ms.get(&shown).copied()
    }
}

#[cfg(test)]
#[path = "av_flip_time_tests.rs"]
mod tests;
