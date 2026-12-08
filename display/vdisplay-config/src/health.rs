//! vdisplay judges its own health (airuleset#1448's rig service contract: `health` + `problems`
//! in `GET /api/status`, so dcontroller never guesses thresholds). Pure: the status in, the
//! verdict out.

use crate::{AudioSource, AudioSync, Rates, Status, Totals};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// The service's verdict on itself; the worst problem wins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    #[default]
    Ok,
    /// It shows and plays, but something is off (drops, underruns, A/V offset, a refused file).
    Warn,
    /// Nothing reaches the screen.
    Bad,
}

/// Frames dropped per second from which the picture is judged uneven (a source faster than the
/// output, or flips missed).
pub const DROPS_WARN_PS: f64 = 1.0;
/// Sound against picture (ms, either side) from which lips are seen out of sync: the ±20 ms
/// the alignment keeps, with room for a frame's swing.
pub const AV_OFFSET_WARN_MS: f64 = 45.0;
/// How long a source listing waits for its turn (s): the service's `LISTING_WAIT`, and the
/// time from which a running listing is judged wedged.
pub const LISTING_WAIT_S: u64 = 10;
/// The health window: rates and the A/V offset are judged over this many one-second periods
/// (one reading more: the window's two ends), so one dropped frame or one late sample never
/// flips the verdict back and forth each second.
pub const HEALTH_WINDOW_PERIODS: usize = 5;

/// What the health is judged on over the last [`HEALTH_WINDOW_PERIODS`] seconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct HealthWindow {
    /// The window's length (s).
    pub secs: f64,
    /// The rates over the whole window.
    pub rates: Rates,
    /// The A/V offset that held through the window (ms): the readings' upper median by size
    /// (of six, the fourth smallest). One or two samples taken mid-alignment never read as out
    /// of sync, and an offset swinging across zero is judged by how far it swings.
    pub av_offset_ms: f64,
}

/// The last readings (s since any fixed start, totals, A/V offset µs), oldest first, all of
/// one NDI source.
#[derive(Debug, Clone, Default)]
pub struct WindowRing {
    readings: VecDeque<(f64, Totals, i64)>,
    source: Option<String>,
}

impl WindowRing {
    /// Take a reading; the window once it spans [`HEALTH_WINDOW_PERIODS`] periods (`None`
    /// before: a service just started has no verdict on its rates yet).
    /// A new source starts a new window: the old one's drops never judge it.
    pub fn push(
        &mut self,
        at_s: f64,
        totals: Totals,
        av_offset_us: i64,
        source: Option<&str>,
    ) -> Option<HealthWindow> {
        if self.source.as_deref() != source {
            self.readings.clear();
            self.source = source.map(str::to_string);
        }
        self.readings.push_back((at_s, totals, av_offset_us));
        // one reading in, at most one out: an `if`, never a loop a mutant could make endless
        if self.readings.len() > HEALTH_WINDOW_PERIODS + 1 {
            self.readings.pop_front();
        }
        if self.readings.len() < HEALTH_WINDOW_PERIODS + 1 {
            return None;
        }
        let (first, last) = (self.readings.front()?, self.readings.back()?);
        let secs = last.0 - first.0;
        let mut offsets: Vec<i64> = self.readings.iter().map(|r| r.2).collect();
        offsets.sort_by_key(|o| o.unsigned_abs());
        let held = offsets[offsets.len() / 2];
        Some(HealthWindow {
            secs,
            rates: Rates::between(first.1, last.1, secs),
            av_offset_ms: held as f64 / 1000.0,
        })
    }
}

/// The verdict on `s` and every problem behind it, each a line for the operator.
pub fn judge(s: &Status) -> (Health, Vec<String>) {
    let mut out: Vec<(Health, String)> = Vec::new();
    if let Some(e) = &s.config_error {
        out.push((
            Health::Warn,
            format!("config file refused, running on the defaults: {e}"),
        ));
    }
    if !s.ndi_connected {
        let what = match &s.config.video.ndi_source {
            Some(name) => format!("NDI source {name} not connected"),
            None => "no NDI source connected (fleet default)".to_string(),
        };
        out.push((Health::Bad, format!("{what}: nothing on the screen")));
    } else if let Some(w) = &s.window {
        judge_window(s, w, &mut out);
    }
    if let Some(e) = &s.console_error {
        out.push((
            Health::Warn,
            format!("console not hidden, its text may show while no picture is out: {e}"),
        ));
    }
    if let Some(busy) = s.listing_busy_s.filter(|b| *b >= LISTING_WAIT_S as f64) {
        out.push((
            Health::Warn,
            format!("source listing stuck for {busy:.0} s (a device call hangs)"),
        ));
    }
    let health = out.iter().map(|p| p.0).max().unwrap_or_default();
    (health, out.into_iter().map(|p| p.1).collect())
}

/// The rate-based problems of a connected source, judged over the window.
fn judge_window(s: &Status, w: &HealthWindow, out: &mut Vec<(Health, String)>) {
    let r = &w.rates;
    if r.video_received_fps <= 0.0 {
        out.push((Health::Bad, "the NDI source sends no picture".to_string()));
    } else if r.video_presented_fps <= 0.0 {
        out.push((
            Health::Bad,
            "pictures arrive but none reaches the screen (HDMI output)".to_string(),
        ));
    } else {
        if r.video_dropped_ps >= DROPS_WARN_PS {
            out.push((
                Health::Warn,
                format!(
                    "{:.1} frames/s dropped ({:.1} received, {:.1} shown)",
                    r.video_dropped_ps, r.video_received_fps, r.video_presented_fps
                ),
            ));
        }
        if s.config.audio.source == AudioSource::Ndi {
            if r.audio_frames_ps <= 0.0 {
                out.push((Health::Warn, "the NDI source sends no sound".to_string()));
            } else if w.av_offset_ms >= AV_OFFSET_WARN_MS
                // lowest_latency never pads: an earlier sound than the picture is the chosen
                // trade (owner 8.12.2026), reported in av_offset_ms, never a problem
                || (s.config.audio.sync == AudioSync::LipSync
                    && w.av_offset_ms <= -AV_OFFSET_WARN_MS)
            {
                out.push((
                    Health::Warn,
                    format!("sound {:+.0} ms against the picture", w.av_offset_ms),
                ));
            }
        }
    }
    if s.config.audio.source != AudioSource::Off && r.audio_underruns_ps > 0.0 {
        out.push((
            Health::Warn,
            format!(
                "sound underruns {:.1}/s on {}",
                r.audio_underruns_ps, s.config.audio.pcm
            ),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Rates};

    /// A box showing and playing well: 50 fps in and out, sound in step.
    fn good() -> Status {
        Status {
            app: "vdisplay".into(),
            version: "0".into(),
            run_id: "r".into(),
            health: Health::Ok,
            problems: vec![],
            config: Config::default(),
            config_error: None,
            console_error: None,
            ndi_connected: true,
            ndi_source_name: Some("STRIH-SNV (program)".into()),
            ndi_color: Some("UYVY_BGRA".into()),
            ndi_bandwidth: Some(crate::VideoBandwidth::Full),
            output_format: Some("UYVY".into()),
            totals: Default::default(),
            rates: Rates {
                video_received_fps: 50.0,
                video_presented_fps: 50.0,
                video_dropped_ps: 0.0,
                audio_frames_ps: 50.0,
                audio_underruns_ps: 0.0,
                ..Default::default()
            },
            av_offset_ms: 3.0,
            sound_delay_ms: Some(80.0),
            picture_delay_ms: Some(77.0),
            picture_hold_ms: 50.0,
            limiter_reduction_db: 0.0,
            listing_busy_s: None,
            window: Some(HealthWindow {
                secs: 5.0,
                rates: Rates {
                    video_received_fps: 50.0,
                    video_presented_fps: 50.0,
                    video_dropped_ps: 0.0,
                    audio_frames_ps: 50.0,
                    audio_underruns_ps: 0.0,
                    ..Default::default()
                },
                av_offset_ms: 3.0,
            }),
        }
    }

    fn w(s: &mut Status) -> &mut HealthWindow {
        s.window.as_mut().unwrap()
    }

    fn verdict(f: impl FnOnce(&mut Status)) -> (Health, Vec<String>) {
        let mut s = good();
        f(&mut s);
        judge(&s)
    }

    #[test]
    fn a_box_showing_and_playing_is_ok_with_no_problems() {
        assert_eq!(judge(&good()), (Health::Ok, vec![]));
    }

    #[test]
    fn health_orders_ok_below_warn_below_bad_and_serializes_lowercase() {
        assert!(Health::Ok < Health::Warn && Health::Warn < Health::Bad);
        assert_eq!(serde_json::to_string(&Health::Warn).unwrap(), "\"warn\"");
    }

    #[test]
    fn no_source_is_bad_and_names_the_pinned_one() {
        let (h, p) = verdict(|s| {
            s.ndi_connected = false;
            s.config.video.ndi_source = Some("CAM2".into());
        });
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            vec!["NDI source CAM2 not connected: nothing on the screen"]
        );
        let (h, p) = verdict(|s| s.ndi_connected = false);
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            vec!["no NDI source connected (fleet default): nothing on the screen"]
        );
    }

    #[test]
    fn a_source_sending_no_picture_is_bad() {
        let (h, p) = verdict(|s| w(s).rates.video_received_fps = 0.0);
        assert_eq!((h, p.len()), (Health::Bad, 1));
        assert!(p[0].contains("sends no picture"), "{p:?}");
    }

    #[test]
    fn pictures_that_never_reach_the_screen_are_bad() {
        let (h, p) = verdict(|s| w(s).rates.video_presented_fps = 0.0);
        assert_eq!((h, p.len()), (Health::Bad, 1));
        assert!(p[0].contains("HDMI output"), "{p:?}");
    }

    #[test]
    fn drops_warn_from_one_a_second() {
        assert_eq!(verdict(|s| w(s).rates.video_dropped_ps = 0.9).0, Health::Ok);
        let (h, p) = verdict(|s| w(s).rates.video_dropped_ps = 1.0);
        assert_eq!(h, Health::Warn);
        assert_eq!(p, vec!["1.0 frames/s dropped (50.0 received, 50.0 shown)"]);
    }

    #[test]
    fn missing_sound_warns_only_when_the_sound_comes_from_ndi() {
        let (h, p) = verdict(|s| w(s).rates.audio_frames_ps = 0.0);
        assert_eq!(
            (h, p),
            (Health::Warn, vec!["the NDI source sends no sound".into()])
        );
        let quiet_off = verdict(|s| {
            w(s).rates.audio_frames_ps = 0.0;
            s.config.audio.source = AudioSource::Off;
        });
        assert_eq!(quiet_off, (Health::Ok, vec![]));
    }

    #[test]
    fn an_av_offset_warns_from_45_ms_either_side_with_lip_sync() {
        let lip = |s: &mut Status, ms: f64| {
            s.config.audio.sync = AudioSync::LipSync;
            w(s).av_offset_ms = ms;
        };
        assert_eq!(verdict(|s| lip(s, 44.9)).0, Health::Ok);
        assert_eq!(verdict(|s| lip(s, -44.9)).0, Health::Ok);
        let (h, p) = verdict(|s| lip(s, -45.0));
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["sound -45 ms against the picture".into()]
            )
        );
        assert_eq!(verdict(|s| lip(s, 45.0)).0, Health::Warn);
    }

    #[test]
    fn with_the_lowest_latency_only_a_late_sound_warns() {
        // the default: the sound is never padded, so an earlier one is the choice, not a fault
        assert_eq!(s_default_sync(), AudioSync::LowestLatency);
        assert_eq!(
            verdict(|s| w(s).av_offset_ms = -300.0),
            (Health::Ok, vec![])
        );
        assert_eq!(verdict(|s| w(s).av_offset_ms = 44.9).0, Health::Ok);
        let (h, p) = verdict(|s| w(s).av_offset_ms = 45.0);
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["sound +45 ms against the picture".into()]
            )
        );
    }

    fn s_default_sync() -> AudioSync {
        Config::default().audio.sync
    }

    #[test]
    fn underruns_warn_unless_the_sound_is_off() {
        let (h, p) = verdict(|s| w(s).rates.audio_underruns_ps = 0.5);
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["sound underruns 0.5/s on default".into()]
            )
        );
        let off = verdict(|s| {
            w(s).rates.audio_underruns_ps = 0.5;
            s.config.audio.source = AudioSource::Off;
        });
        assert_eq!(off, (Health::Ok, vec![]));
    }

    #[test]
    fn a_console_left_in_text_mode_warns() {
        let (h, p) = verdict(|s| s.console_error = Some("KDSETMODE KD_GRAPHICS: EPERM".into()));
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec![
                    "console not hidden, its text may show while no picture is out: \
                     KDSETMODE KD_GRAPHICS: EPERM"
                        .into()
                ]
            )
        );
    }

    #[test]
    fn a_stuck_listing_warns_from_ten_seconds() {
        assert_eq!(verdict(|s| s.listing_busy_s = Some(9.9)).0, Health::Ok);
        assert_eq!(LISTING_WAIT_S, 10);
        let (h, p) = verdict(|s| s.listing_busy_s = Some(12.0));
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["source listing stuck for 12 s (a device call hangs)".into()]
            )
        );
    }

    #[test]
    fn a_refused_file_warns_and_the_worst_problem_sets_the_health() {
        let (h, p) = verdict(|s| {
            s.config_error = Some("version 2".into());
            s.ndi_connected = false;
        });
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            vec![
                "config file refused, running on the defaults: version 2".to_string(),
                "no NDI source connected (fleet default): nothing on the screen".to_string(),
            ]
        );
        let (h, _) = verdict(|s| s.config_error = Some("x".into()));
        assert_eq!(h, Health::Warn);
    }

    #[test]
    fn the_rates_of_the_moment_never_judge_only_the_window_does() {
        // a first reading after start (or one odd second) reads 0 fps: no verdict on it
        let (h, p) = verdict(|s| {
            s.rates = Rates::default();
            s.av_offset_ms = 400.0;
        });
        assert_eq!((h, p), (Health::Ok, vec![]));
        // no window yet (just started): a connected source has no rate problem to report
        let (h, p) = verdict(|s| s.window = None);
        assert_eq!((h, p), (Health::Ok, vec![]));
        // but a missing source is judged at once
        let (h, _) = verdict(|s| {
            s.window = None;
            s.ndi_connected = false;
        });
        assert_eq!(h, Health::Bad);
    }

    #[test]
    fn a_sound_only_source_is_bad_with_no_sound_line() {
        let (h, p) = verdict(|s| {
            w(s).rates.video_received_fps = 0.0;
            w(s).rates.video_presented_fps = 0.0;
        });
        assert_eq!(
            (h, p),
            (Health::Bad, vec!["the NDI source sends no picture".into()])
        );
    }

    fn totals(presented: u64, underruns: u64) -> Totals {
        Totals {
            video_received: presented,
            video_presented: presented,
            audio_underruns: underruns,
            ..Totals::default()
        }
    }

    #[test]
    fn the_window_spans_five_readings_and_slides() {
        let mut ring = WindowRing::default();
        let a = Some("A");
        for i in 0..HEALTH_WINDOW_PERIODS {
            assert_eq!(
                ring.push(i as f64, totals(50 * i as u64, 0), 0, a),
                None,
                "{i}"
            );
        }
        let got = ring.push(5.0, totals(250, 1), 0, a).unwrap();
        assert_eq!(got.secs, 5.0);
        assert_eq!(got.rates.video_presented_fps, 50.0);
        assert_eq!(got.rates.audio_underruns_ps, 0.2);
        // the oldest reading leaves: the window is the last five seconds
        let got = ring.push(6.0, totals(250, 1), 0, a).unwrap();
        assert_eq!((got.secs, got.rates.video_presented_fps), (5.0, 40.0));
    }

    fn window_of(offsets: &[i64]) -> f64 {
        let mut ring = WindowRing::default();
        let mut last = None;
        for (i, o) in offsets.iter().enumerate() {
            last = ring.push(i as f64, totals(0, 0), *o, Some("A"));
        }
        last.unwrap().av_offset_ms
    }

    #[test]
    fn the_window_offset_is_the_median_by_size() {
        // one or two samples mid-alignment never count
        assert_eq!(
            window_of(&[3_000, 3_000, 3_000, 3_000, 60_000, -90_000]),
            3.0
        );
        // three of six far out: out of sync
        assert_eq!(
            window_of(&[60_000, -50_000, 70_000, 48_000, -46_000, 90_000]),
            60.0
        );
        // swinging across zero is judged by the swing, not its pass through 0
        assert_eq!(
            window_of(&[-60_000, 5_000, -60_000, 5_000, -60_000, 5_000]),
            -60.0
        );
    }

    #[test]
    fn a_new_source_starts_a_new_window() {
        let mut ring = WindowRing::default();
        for i in 0..=HEALTH_WINDOW_PERIODS {
            ring.push(i as f64, totals(0, 0), 0, Some("A"));
        }
        assert!(ring.push(6.0, totals(0, 0), 0, Some("A")).is_some());
        // the new source's first readings have no window yet: the old one's never judge it
        assert_eq!(ring.push(7.0, totals(0, 0), 0, Some("B")), None);
        for i in 8..=11 {
            assert_eq!(ring.push(i as f64, totals(0, 0), 0, Some("B")), None, "{i}");
        }
        let w = ring.push(12.0, totals(250, 0), 0, Some("B")).unwrap();
        assert_eq!(w.secs, 5.0);
        // a lost connection (None) is a change too
        assert_eq!(ring.push(13.0, totals(250, 0), 0, None), None);
    }
}
