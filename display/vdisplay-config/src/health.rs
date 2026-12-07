//! vdisplay judges its own health (airuleset#1448's rig service contract: `health` + `problems`
//! in `GET /api/status`, so dcontroller never guesses thresholds). Pure: the status in, the
//! verdict out.

use crate::{AudioSource, Status};
use serde::{Deserialize, Serialize};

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
/// A source listing running longer than this (s) is wedged (`LISTING_WAIT` in the service).
pub const LISTING_STUCK_S: f64 = 10.0;

/// The verdict on `s` and every problem behind it, each a line for the operator.
pub fn judge(s: &Status) -> (Health, Vec<String>) {
    let mut out: Vec<(Health, String)> = Vec::new();
    let r = &s.rates;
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
    } else if r.video_received_fps <= 0.0 {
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
            } else if s.av_offset_ms.abs() >= AV_OFFSET_WARN_MS {
                out.push((
                    Health::Warn,
                    format!("sound {:+.0} ms against the picture", s.av_offset_ms),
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
    if let Some(busy) = s.listing_busy_s.filter(|b| *b >= LISTING_STUCK_S) {
        out.push((
            Health::Warn,
            format!("source listing stuck for {busy:.0} s (a device call hangs)"),
        ));
    }
    let health = out.iter().map(|p| p.0).max().unwrap_or_default();
    (health, out.into_iter().map(|p| p.1).collect())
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
            ndi_connected: true,
            ndi_source_name: Some("STRIH-SNV (program)".into()),
            totals: Default::default(),
            rates: Rates {
                video_received_fps: 50.0,
                video_presented_fps: 50.0,
                video_dropped_ps: 0.0,
                audio_frames_ps: 50.0,
                audio_underruns_ps: 0.0,
            },
            av_offset_ms: 3.0,
            limiter_reduction_db: 0.0,
            listing_busy_s: None,
        }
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
        let (h, p) = verdict(|s| s.rates.video_received_fps = 0.0);
        assert_eq!((h, p.len()), (Health::Bad, 1));
        assert!(p[0].contains("sends no picture"), "{p:?}");
    }

    #[test]
    fn pictures_that_never_reach_the_screen_are_bad() {
        let (h, p) = verdict(|s| s.rates.video_presented_fps = 0.0);
        assert_eq!((h, p.len()), (Health::Bad, 1));
        assert!(p[0].contains("HDMI output"), "{p:?}");
    }

    #[test]
    fn drops_warn_from_one_a_second() {
        assert_eq!(verdict(|s| s.rates.video_dropped_ps = 0.9).0, Health::Ok);
        let (h, p) = verdict(|s| s.rates.video_dropped_ps = 1.0);
        assert_eq!(h, Health::Warn);
        assert_eq!(p, vec!["1.0 frames/s dropped (50.0 received, 50.0 shown)"]);
    }

    #[test]
    fn missing_sound_warns_only_when_the_sound_comes_from_ndi() {
        let (h, p) = verdict(|s| s.rates.audio_frames_ps = 0.0);
        assert_eq!(
            (h, p),
            (Health::Warn, vec!["the NDI source sends no sound".into()])
        );
        let quiet_off = verdict(|s| {
            s.rates.audio_frames_ps = 0.0;
            s.config.audio.source = AudioSource::Off;
        });
        assert_eq!(quiet_off, (Health::Ok, vec![]));
    }

    #[test]
    fn an_av_offset_warns_from_45_ms_either_side() {
        assert_eq!(verdict(|s| s.av_offset_ms = 44.9).0, Health::Ok);
        assert_eq!(verdict(|s| s.av_offset_ms = -44.9).0, Health::Ok);
        let (h, p) = verdict(|s| s.av_offset_ms = -45.0);
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["sound -45 ms against the picture".into()]
            )
        );
        assert_eq!(verdict(|s| s.av_offset_ms = 45.0).0, Health::Warn);
    }

    #[test]
    fn underruns_warn_unless_the_sound_is_off() {
        let (h, p) = verdict(|s| s.rates.audio_underruns_ps = 0.5);
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["sound underruns 0.5/s on default".into()]
            )
        );
        let off = verdict(|s| {
            s.rates.audio_underruns_ps = 0.5;
            s.config.audio.source = AudioSource::Off;
        });
        assert_eq!(off, (Health::Ok, vec![]));
    }

    #[test]
    fn a_stuck_listing_warns_from_ten_seconds() {
        assert_eq!(verdict(|s| s.listing_busy_s = Some(9.9)).0, Health::Ok);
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
}
