//! vdisplay judges its own health (airuleset#1448's rig service contract: `health` + `problems`
//! in `GET /api/status`, so dcontroller never guesses thresholds). Pure: the status in, the
//! verdict out.

use crate::{AudioSource, AudioSync, Rates, ScreenConfig, ScreenStatus, Status, Totals};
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
/// Pictures ready too late for a wall per second from which its reserve is judged too short
/// (vstack#130).
pub const WALL_LATE_WARN_PS: f64 = 0.5;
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

/// The verdict on the whole service and every problem behind it, each a line for the operator:
/// the process's own (the config file, the console, a stuck listing) and every screen's, which
/// begin with the screen's key (vstack#67). The screens' own verdicts are in `s.screens`.
pub fn judge(s: &Status) -> (Health, Vec<String>) {
    let mut out: Vec<(Health, String)> = Vec::new();
    if let Some(e) = &s.config_error {
        out.push((Health::Warn, format!("config file: {e}")));
    }
    for (key, screen) in &s.screens {
        for p in &screen.problems {
            out.push((screen.health, format!("{key}: {p}")));
        }
    }
    for r in &s.receivers {
        if let Some(p) = &r.library_problem {
            let screens = r.screens.join(", ");
            out.push((Health::Warn, format!("{screens}: {p}")));
        }
    }
    if let Some(e) = &s.console_error {
        out.push((
            Health::Warn,
            format!("console not hidden, its text may show while no picture is out: {e}"),
        ));
    }
    if let Some(e) = &s.cpus_error {
        out.push((
            Health::Warn,
            format!("CPU cores from the config not applied: {e}"),
        ));
    }
    if let Some(e) = &s.machine_error {
        out.push((
            Health::Warn,
            format!("machine identity not read, dcontroller cannot place this service: {e}"),
        ));
    }
    if let Some(e) = &s.state_error {
        out.push((Health::Warn, format!("on/off state: {e}")));
    }
    if let Some(busy) = s.listing_busy_s.filter(|b| *b >= LISTING_WAIT_S as f64) {
        out.push((
            Health::Warn,
            format!("source listing stuck for {busy:.0} s (a device call hangs)"),
        ));
    }
    let worst = s
        .screens
        .values()
        .map(|v| v.health)
        .max()
        .unwrap_or_default();
    let health = out.iter().map(|p| p.0).max().unwrap_or_default().max(worst);
    (health, out.into_iter().map(|p| p.1).collect())
}

/// One screen's verdict under its config `c` and every problem behind it. A dark screen
/// (`enabled: false`) has none.
pub fn judge_screen(s: &ScreenStatus, c: &ScreenConfig) -> (Health, Vec<String>) {
    let mut out: Vec<(Health, String)> = Vec::new();
    if !c.enabled {
        return (Health::Ok, vec![]);
    }
    let output_down = s.output.is_none() && s.output_problem.is_some();
    if !s.ndi_connected {
        let what = match &c.video.ndi_source {
            Some(name) => format!("NDI source {name} not connected"),
            None => "no NDI source connected (fleet default)".to_string(),
        };
        let screen = if s.totals.video_presented > 0 && !output_down {
            "no new picture, the screen keeps the last one"
        } else {
            "nothing on the screen"
        };
        out.push((Health::Bad, format!("{what}: {screen}")));
    }
    if let Some(p) = &s.output_problem {
        out.push(match s.output {
            Some(_) => (Health::Warn, format!("HDMI output: {p}")),
            None => (
                Health::Bad,
                format!("nothing on the screen, its HDMI output does not open: {p}"),
            ),
        });
    }
    if s.ndi_connected {
        if let Some(p) = part_outside(s, c).filter(|_| !output_down) {
            out.push((Health::Warn, p));
        }
        if s.returning {
            let wait = c.video.return_wait_s.unwrap_or_default();
            out.push((
                Health::Warn,
                format!("the source is back: the last picture stays until a good one comes, {wait} s at the longest"),
            ));
        } else if let Some(w) = &s.window {
            judge_window(c, w, output_down, &mut out);
        }
        if let Some(p) = &s.wall_problem {
            out.push((Health::Warn, format!("wall out of step: {p}")));
        }
    }
    let health = out.iter().map(|p| p.0).max().unwrap_or_default();
    (health, out.into_iter().map(|p| p.1).collect())
}

/// The part a screen should show is not in the picture its source sends (vstack#215).
fn part_outside(s: &ScreenStatus, c: &ScreenConfig) -> Option<String> {
    let part = c.video.part?;
    let frame = s.ndi_frame.as_deref()?;
    let (w, h) = frame.split_once('x')?;
    (!part.within(w.parse().ok()?, h.parse().ok()?)).then(|| {
        format!(
            "the part {part} is not in the source's picture ({frame}): the whole picture is shown"
        )
    })
}

/// The rate-based problems of a connected source, judged over the window. `output_down`: that no
/// picture is shown is already said, with its reason (vstack#216).
fn judge_window(
    c: &ScreenConfig,
    w: &HealthWindow,
    output_down: bool,
    out: &mut Vec<(Health, String)>,
) {
    let r = &w.rates;
    if r.video_received_fps <= 0.0 {
        out.push((Health::Bad, "the NDI source sends no picture".to_string()));
    } else if r.video_presented_fps <= 0.0 {
        if !output_down {
            out.push((
                Health::Bad,
                "pictures arrive but none reaches the screen (HDMI output)".to_string(),
            ));
        }
    } else {
        let mut reserve_cures = 0.0;
        if let Some(ms) = c.video.wall_reserve_ms {
            if r.wall_late_ps >= WALL_LATE_WARN_PS {
                // a late picture costs at most itself: those drops are not a second reason
                reserve_cures = r.wall_late_ps;
                out.push((
                    Health::Warn,
                    format!(
                        "{:.1} pictures/s come too late for the wall: raise wall_reserve_ms ({ms})",
                        r.wall_late_ps
                    ),
                ));
            }
        }
        if r.video_dropped_ps - reserve_cures >= DROPS_WARN_PS {
            out.push((
                Health::Warn,
                format!(
                    "{:.1} frames/s dropped ({:.1} received, {:.1} shown)",
                    r.video_dropped_ps, r.video_received_fps, r.video_presented_fps
                ),
            ));
        }
        if r.wall_apart_ps >= DROPS_WARN_PS {
            out.push((
                Health::Warn,
                format!(
                    "{:.1} pictures/s shown in another refresh than on the wall's first screen",
                    r.wall_apart_ps
                ),
            ));
        }
        if c.audio.source == AudioSource::Ndi {
            if r.audio_frames_ps <= 0.0 {
                out.push((Health::Warn, "the NDI source sends no sound".to_string()));
            } else if w.av_offset_ms >= AV_OFFSET_WARN_MS
                // lowest_latency never pads: an earlier sound than the picture is the chosen
                // trade (owner 8.12.2026), reported in av_offset_ms, never a problem
                || (c.audio.sync == AudioSync::LipSync
                    && w.av_offset_ms <= -AV_OFFSET_WARN_MS)
            {
                out.push((
                    Health::Warn,
                    format!("sound {:+.0} ms against the picture", w.av_offset_ms),
                ));
            }
        }
    }
    if c.audio.source != AudioSource::Off && r.audio_underruns_ps > 0.0 {
        out.push((
            Health::Warn,
            format!(
                "sound underruns {:.1}/s on {}",
                r.audio_underruns_ps, c.audio.pcm
            ),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Rates, ScreenConfig, ScreenStatus};

    /// A screen showing and playing well: 50 fps in and out, sound in step.
    fn good() -> ScreenStatus {
        ScreenStatus {
            health: Health::Ok,
            problems: vec![],
            enabled: true,
            output: Some("/dev/dri/card0 HDMI-A-1 1920x1080@50".into()),
            output_problem: None,
            ndi_connected: true,
            ndi_source_name: Some("STRIH-SNV (program)".into()),
            ndi_color: Some("UYVY_BGRA".into()),
            ndi_frame: Some("1920x1080".into()),
            ndi_bandwidth: Some(crate::VideoBandwidth::Full),
            output_format: Some("UYVY".into()),
            totals: Default::default(),
            rates: Rates {
                video_received_fps: 50.0,
                video_presented_fps: 50.0,
                video_dropped_ps: 0.0,
                wall_apart_ps: 0.0,
                wall_late_ps: 0.0,
                audio_frames_ps: 50.0,
                audio_underruns_ps: 0.0,
                ..Default::default()
            },
            av_offset_ms: 3.0,
            sound_delay_ms: Some(80.0),
            sound_rate_ppm: 0.0,
            picture_delay_ms: Some(77.0),
            picture_hold_ms: 50.0,
            limiter_reduction_db: 0.0,
            wall_problem: None,
            returning: false,
            window: Some(HealthWindow {
                secs: 5.0,
                rates: Rates {
                    video_received_fps: 50.0,
                    video_presented_fps: 50.0,
                    video_dropped_ps: 0.0,
                    wall_apart_ps: 0.0,
                    wall_late_ps: 0.0,
                    audio_frames_ps: 50.0,
                    audio_underruns_ps: 0.0,
                    ..Default::default()
                },
                av_offset_ms: 3.0,
            }),
        }
    }

    fn w(s: &mut ScreenStatus) -> &mut HealthWindow {
        s.window.as_mut().unwrap()
    }

    /// One screen's verdict after `f` changed the good screen or its config.
    fn verdict(f: impl FnOnce(&mut ScreenStatus, &mut ScreenConfig)) -> (Health, Vec<String>) {
        let (mut s, mut c) = (good(), ScreenConfig::default());
        f(&mut s, &mut c);
        judge_screen(&s, &c)
    }

    /// A process with one screen; its verdict after `f`, the screen judged first as the service
    /// does.
    fn process(f: impl FnOnce(&mut Status)) -> (Health, Vec<String>) {
        let mut s = Status {
            app: "vdisplay".into(),
            version: "0".into(),
            run_id: "r".into(),
            health: Health::Ok,
            problems: vec![],
            config: Config::default(),
            config_error: None,
            console_error: None,
            cpu_pct: 0.0,
            minor_faults_ps: 0.0,
            cpus: None,
            cpus_error: None,
            listing_busy_s: None,
            contract: 2,
            machine: None,
            machine_error: None,
            state: crate::rig::PowerState::On,
            switchable: true,
            state_error: None,
            screens: [("HDMI-A-1".to_string(), good())].into(),
            receivers: vec![],
        };
        f(&mut s);
        let c = ScreenConfig::default();
        for v in s.screens.values_mut() {
            (v.health, v.problems) = judge_screen(v, &c);
        }
        judge(&s)
    }

    #[test]
    fn a_box_showing_and_playing_is_ok_with_no_problems() {
        assert_eq!(verdict(|_, _| {}), (Health::Ok, vec![]));
        assert_eq!(process(|_| {}), (Health::Ok, vec![]));
    }

    #[test]
    fn health_orders_ok_below_warn_below_bad_and_serializes_lowercase() {
        assert!(Health::Ok < Health::Warn && Health::Warn < Health::Bad);
        assert_eq!(serde_json::to_string(&Health::Warn).unwrap(), "\"warn\"");
    }

    #[test]
    fn no_source_is_bad_and_names_the_pinned_one() {
        let (h, p) = verdict(|s, c| {
            s.ndi_connected = false;
            c.video.ndi_source = Some("CAM2".into());
        });
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            vec!["NDI source CAM2 not connected: nothing on the screen"]
        );
        let (h, p) = verdict(|s, _| s.ndi_connected = false);
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            vec!["no NDI source connected (fleet default): nothing on the screen"]
        );
        // it played: the last picture stays (vstack#148), so there is something on the screen
        let (h, p) = verdict(|s, c| {
            s.ndi_connected = false;
            s.totals.video_presented = 1;
            c.video.ndi_source = Some("CAM2".into());
        });
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            vec!["NDI source CAM2 not connected: no new picture, the screen keeps the last one"]
        );
    }

    #[test]
    fn a_source_sending_no_picture_is_bad() {
        let (h, p) = verdict(|s, _| w(s).rates.video_received_fps = 0.0);
        assert_eq!((h, p.len()), (Health::Bad, 1));
        assert!(p[0].contains("sends no picture"), "{p:?}");
    }

    #[test]
    fn pictures_that_never_reach_the_screen_are_bad() {
        let (h, p) = verdict(|s, _| w(s).rates.video_presented_fps = 0.0);
        assert_eq!((h, p.len()), (Health::Bad, 1));
        assert!(p[0].contains("HDMI output"), "{p:?}");
    }

    /// vstack#215: the whole picture on a screen that should show a part of it.
    #[test]
    fn a_part_outside_the_sources_picture_warns() {
        let part = |c: &mut ScreenConfig, p: &str| c.video.part = Some(p.parse().unwrap());
        assert_eq!(verdict(|_, c| part(c, "960x540+960+540")).0, Health::Ok);
        let (h, p) = verdict(|_, c| part(c, "860x360+1720+0"));
        assert_eq!((h, p.len()), (Health::Warn, 1), "{p:?}");
        assert!(p[0].contains("860x360+1720+0"), "{p:?}");
        assert!(p[0].contains("(1920x1080): the whole picture"), "{p:?}");
        // no picture yet: nothing to say about its size
        let (h, _) = verdict(|s, c| {
            s.ndi_frame = None;
            part(c, "860x360+1720+0");
        });
        assert_eq!(h, Health::Ok);
    }

    /// vstack#130: a wall out of step is said, with its reason.
    #[test]
    fn a_wall_out_of_step_warns() {
        assert_eq!(verdict(|s, _| w(s).rates.wall_apart_ps = 0.9).0, Health::Ok);
        let (h, p) = verdict(|s, _| w(s).rates.wall_apart_ps = 1.0);
        assert_eq!(h, Health::Warn);
        assert!(
            p[0].contains("1.0 pictures/s shown in another refresh"),
            "{p:?}"
        );
        // a reserve too short leaves out about one picture a second: one reason, on either side
        // of one a second
        for late in [0.5, 0.98, 1.02] {
            let (h, p) = verdict(|s, c| {
                w(s).rates.video_dropped_ps = late;
                w(s).rates.wall_late_ps = late;
                c.video.wall_reserve_ms = Some(15);
            });
            assert_eq!((h, p.len()), (Health::Warn, 1), "{p:?}");
            assert!(p[0].contains("wall_reserve_ms"), "{p:?}");
        }
        // drops of another kind are not the reserve's
        let (h, p) = verdict(|s, c| {
            w(s).rates.video_dropped_ps = 1.0;
            w(s).rates.wall_late_ps = 0.4;
            c.video.wall_reserve_ms = Some(15);
        });
        assert_eq!((h, p.len()), (Health::Warn, 1), "{p:?}");
        assert!(p[0].contains("frames/s dropped"), "{p:?}");
        // both: a sender faster than the output, and pictures too late
        let (h, p) = verdict(|s, c| {
            w(s).rates.video_dropped_ps = 10.0;
            w(s).rates.wall_late_ps = 0.6;
            c.video.wall_reserve_ms = Some(15);
        });
        assert_eq!((h, p.len()), (Health::Warn, 2), "{p:?}");
        // vstack#216: an output that does not open says why, and once
        let (h, p) = verdict(|s, _| {
            s.output = None;
            s.output_problem = Some("/dev/dri/card0: no such DRM card".into());
            w(s).rates.video_presented_fps = 0.0;
        });
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            ["nothing on the screen, its HDMI output does not open: /dev/dri/card0: no such DRM card"]
        );
        // with no source either both are said
        let (h, p) = verdict(|s, _| {
            s.output = None;
            s.output_problem = Some("no DRM card found".into());
            s.ndi_connected = false;
            s.totals.video_presented = 3;
        });
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            [
                "no NDI source connected (fleet default): nothing on the screen",
                "nothing on the screen, its HDMI output does not open: no DRM card found"
            ],
            "the picture shown before went with the output"
        );
        // a dark screen shows no whole picture, and what is dark comes before the sound
        let (h, p) = verdict(|s, c| {
            s.output = None;
            s.output_problem = Some("no DRM card found".into());
            c.video.part = Some("860x360+1720+0".parse().unwrap());
            w(s).rates.audio_underruns_ps = 5.0;
        });
        assert_eq!((h, p.len()), (Health::Bad, 2), "{p:?}");
        assert!(p[0].contains("does not open: no DRM card found"), "{p:?}");
        assert!(p[1].contains("underrun"), "{p:?}");
        // an open output that is not the one the settings name shows its pictures
        let (h, p) = verdict(|s, _| s.output_problem = Some("card1 is used".into()));
        assert_eq!(h, Health::Warn);
        assert_eq!(p, ["HDMI output: card1 is used"]);
        // and keeps the last one when the source goes
        let (h, p) = verdict(|s, _| {
            s.output_problem = Some("card1 is used".into());
            s.ndi_connected = false;
            s.totals.video_presented = 3;
        });
        assert_eq!((h, p.len()), (Health::Bad, 2), "{p:?}");
        assert!(p[0].contains("the screen keeps the last one"), "{p:?}");
        // one that is open and shows nothing for a reason nobody knows
        let (h, p) = verdict(|s, _| w(s).rates.video_presented_fps = 0.0);
        assert_eq!(h, Health::Bad);
        assert!(p[0].contains("none reaches the screen"), "{p:?}");
        let (h, p) = verdict(|s, _| s.wall_problem = Some("two senders".into()));
        assert_eq!(h, Health::Warn);
        assert!(p[0].contains("two senders"), "{p:?}");
        // none is shown while the screen waits for a good one: that is no failed output
        let (h, p) = verdict(|s, _| {
            s.returning = true;
            w(s).rates.video_presented_fps = 0.0;
        });
        assert_eq!((h, p.len()), (Health::Warn, 1), "{p:?}");
        assert!(p[0].contains("20 s at the longest"), "{p:?}");
        // also in the first seconds of the new connection, which has no window yet
        let (h, p) = verdict(|s, _| {
            s.returning = true;
            s.window = None;
        });
        assert_eq!((h, p.len()), (Health::Warn, 1), "{p:?}");
    }

    #[test]
    fn drops_warn_from_one_a_second() {
        assert_eq!(
            verdict(|s, _| w(s).rates.video_dropped_ps = 0.9).0,
            Health::Ok
        );
        let (h, p) = verdict(|s, _| w(s).rates.video_dropped_ps = 1.0);
        assert_eq!(h, Health::Warn);
        assert_eq!(p, vec!["1.0 frames/s dropped (50.0 received, 50.0 shown)"]);
    }

    #[test]
    fn missing_sound_warns_only_when_the_sound_comes_from_ndi() {
        let (h, p) = verdict(|s, _| w(s).rates.audio_frames_ps = 0.0);
        assert_eq!(
            (h, p),
            (Health::Warn, vec!["the NDI source sends no sound".into()])
        );
        let quiet_off = verdict(|s, c| {
            w(s).rates.audio_frames_ps = 0.0;
            c.audio.source = AudioSource::Off;
        });
        assert_eq!(quiet_off, (Health::Ok, vec![]));
    }

    #[test]
    fn an_av_offset_warns_from_45_ms_either_side_with_lip_sync() {
        let lip = |s: &mut ScreenStatus, c: &mut ScreenConfig, ms: f64| {
            c.audio.sync = AudioSync::LipSync;
            w(s).av_offset_ms = ms;
        };
        assert_eq!(verdict(|s, c| lip(s, c, 44.9)).0, Health::Ok);
        assert_eq!(verdict(|s, c| lip(s, c, -44.9)).0, Health::Ok);
        let (h, p) = verdict(|s, c| lip(s, c, -45.0));
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["sound -45 ms against the picture".into()]
            )
        );
        assert_eq!(verdict(|s, c| lip(s, c, 45.0)).0, Health::Warn);
    }

    #[test]
    fn with_the_lowest_latency_only_a_late_sound_warns() {
        // the default: the sound is never padded, so an earlier one is the choice, not a fault
        assert_eq!(s_default_sync(), AudioSync::LowestLatency);
        assert_eq!(
            verdict(|s, _| w(s).av_offset_ms = -300.0),
            (Health::Ok, vec![])
        );
        assert_eq!(verdict(|s, _| w(s).av_offset_ms = 44.9).0, Health::Ok);
        let (h, p) = verdict(|s, _| w(s).av_offset_ms = 45.0);
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["sound +45 ms against the picture".into()]
            )
        );
    }

    fn s_default_sync() -> AudioSync {
        ScreenConfig::default().audio.sync
    }

    #[test]
    fn underruns_warn_unless_the_sound_is_off() {
        let (h, p) = verdict(|s, _| w(s).rates.audio_underruns_ps = 0.5);
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["sound underruns 0.5/s on default".into()]
            )
        );
        let off = verdict(|s, c| {
            w(s).rates.audio_underruns_ps = 0.5;
            c.audio.source = AudioSource::Off;
        });
        assert_eq!(off, (Health::Ok, vec![]));
    }

    #[test]
    fn a_console_left_in_text_mode_warns() {
        let (h, p) = process(|s| s.console_error = Some("KDSETMODE KD_GRAPHICS: EPERM".into()));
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

    /// vstack#51: a CPU set the kernel refused keeps the service on its previous cores, and
    /// the operator is told; the cores themselves are never judged.
    #[test]
    fn a_refused_cpu_set_warns() {
        assert_eq!(process(|s| s.cpus = Some(vec![0, 1])), (Health::Ok, vec![]));
        let (h, p) =
            process(|s| s.cpus_error = Some("cpus 7 refused (EINVAL), staying on 0-3".into()));
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec![
                    "CPU cores from the config not applied: cpus 7 refused (EINVAL), staying \
                     on 0-3"
                        .into()
                ]
            )
        );
    }

    #[test]
    fn a_stuck_listing_warns_from_ten_seconds() {
        assert_eq!(process(|s| s.listing_busy_s = Some(9.9)).0, Health::Ok);
        assert_eq!(LISTING_WAIT_S, 10);
        let (h, p) = process(|s| s.listing_busy_s = Some(12.0));
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["source listing stuck for 12 s (a device call hangs)".into()]
            )
        );
    }

    #[test]
    fn what_is_wrong_with_the_file_warns_and_the_worst_problem_sets_the_health() {
        // refused, or used without what is not known (vstack#159): the text says which
        let (h, p) = process(|s| {
            s.config_error = Some("version 3".into());
            s.screens.get_mut("HDMI-A-1").unwrap().ndi_connected = false;
        });
        assert_eq!(h, Health::Bad);
        assert_eq!(
            p,
            vec![
                "config file: version 3".to_string(),
                "HDMI-A-1: no NDI source connected (fleet default): nothing on the screen"
                    .to_string(),
            ]
        );
        let (h, _) = process(|s| s.config_error = Some("x".into()));
        assert_eq!(h, Health::Warn);
    }

    /// vstack#67: the process is as bad as its worst screen, each screen's lines named by its
    /// key, a dark screen judged ok, and no screen at all is no problem of its own.
    #[test]
    fn the_worst_screen_sets_the_process_health_and_names_itself() {
        let (h, p) = process(|s| {
            let mut warn = good();
            warn.window.as_mut().unwrap().rates.video_dropped_ps = 2.0;
            s.screens.insert("HDMI-A-2".into(), warn);
        });
        assert_eq!(h, Health::Warn);
        assert_eq!(
            p,
            vec!["HDMI-A-2: 2.0 frames/s dropped (50.0 received, 50.0 shown)"]
        );
        assert_eq!(process(|s| s.screens.clear()), (Health::Ok, vec![]));
        let dark = ScreenConfig {
            enabled: false,
            ..ScreenConfig::default()
        };
        let mut off = good();
        off.ndi_connected = false;
        assert_eq!(judge_screen(&off, &dark), (Health::Ok, vec![]));
        // a screen's health counts even with no line (never weaker than its screens)
        let mut s = Status {
            screens: [(
                "A".to_string(),
                ScreenStatus {
                    health: Health::Bad,
                    ..good()
                },
            )]
            .into(),
            ..Status {
                app: String::new(),
                version: String::new(),
                run_id: String::new(),
                health: Health::Ok,
                problems: vec![],
                config: Config::default(),
                config_error: None,
                console_error: None,
                cpu_pct: 0.0,
                minor_faults_ps: 0.0,
                cpus: None,
                cpus_error: None,
                listing_busy_s: None,
                contract: 2,
                machine: None,
                machine_error: None,
                state: crate::rig::PowerState::On,
                switchable: true,
                state_error: None,
                screens: Default::default(),
                receivers: vec![],
            }
        };
        assert_eq!(judge(&s), (Health::Bad, vec![]));
        s.screens.clear();
        assert_eq!(judge(&s).0, Health::Ok);
    }

    #[test]
    fn the_rates_of_the_moment_never_judge_only_the_window_does() {
        // a first reading after start (or one odd second) reads 0 fps: no verdict on it
        let (h, p) = verdict(|s, _| {
            s.rates = Rates::default();
            s.av_offset_ms = 400.0;
        });
        assert_eq!((h, p), (Health::Ok, vec![]));
        // no window yet (just started): a connected source has no rate problem to report
        let (h, p) = verdict(|s, _| s.window = None);
        assert_eq!((h, p), (Health::Ok, vec![]));
        // but a missing source is judged at once
        let (h, _) = verdict(|s, _| {
            s.window = None;
            s.ndi_connected = false;
        });
        assert_eq!(h, Health::Bad);
    }

    #[test]
    fn a_sound_only_source_is_bad_with_no_sound_line() {
        let (h, p) = verdict(|s, _| {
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

    /// vstack#75: a refused machine file or an unreadable/unsaved on/off warns (that an off
    /// service that is fine is ok comes from its dark screens: the API's test proves it).
    #[test]
    fn a_machine_or_state_error_warns() {
        let (h, p) = process(|s| s.machine_error = Some("no name".into()));
        assert_eq!(h, Health::Warn);
        assert_eq!(
            p,
            vec!["machine identity not read, dcontroller cannot place this service: no name"]
        );
        let (h, p) = process(|s| s.state_error = Some("state not saved".into()));
        assert_eq!(
            (h, p),
            (
                Health::Warn,
                vec!["on/off state: state not saved".to_string()]
            )
        );
    }

    #[test]
    fn a_library_that_cannot_be_used_warns() {
        let receiver = |library_problem: Option<&str>| crate::ReceiverStatus {
            source: None,
            bandwidth: Default::default(),
            library_problem: library_problem.map(str::to_string),
            connected: None,
            screens: vec!["DP-1".into(), "HDMI-A-1".into()],
        };
        let both = [receiver(None), receiver(Some("nstack cannot be used: x"))];
        let (h, p) = process(|s| s.receivers = both.to_vec());
        let why = "DP-1, HDMI-A-1: nstack cannot be used: x";
        assert_eq!((h, p), (Health::Warn, vec![why.to_string()]));
    }
}
