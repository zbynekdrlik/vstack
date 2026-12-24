//! The UI's config form (vstack#51), as plain text fields: built from a [`Config`], turned back
//! into one with each field's own error. Pure, so `cargo test` covers what the page does.

use crate::{AudioSource, AudioSync, Config, ScreenConfig, Sources, VideoBandwidth, VideoLibrary};

/// The form's fields for one screen, as the page edits them (vstack#67: the page edits one
/// screen at a time, picked by its key).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    /// The screen's key: its DRM connector (e.g. `HDMI-A-1`) or `auto`. Changing it moves the
    /// screen to that connector.
    pub screen: String,
    /// `false` = the port stays dark.
    pub enabled: bool,
    /// Empty = the fleet default source.
    pub ndi_source: String,
    /// `full` or `preview` (vstack#51).
    pub bandwidth: String,
    /// `sdk` or `nstack` (vstack#154).
    pub library: String,
    /// `ndi` or `off`.
    pub audio_source: String,
    /// `lowest_latency` or `lip_sync`.
    pub sync: String,
    pub pcm: String,
    pub latency_ms: String,
    pub gain_db: String,
    /// Empty = no limiter.
    pub limiter_ceiling_dbfs: String,
    pub card: String,
    pub mode: String,
    /// The box's CPU cores (vstack#51, box-wide, not the screen's): `0,1` or `0-1`; empty =
    /// every core the service was started with.
    pub cpus: String,
}

impl Form {
    /// The fields of screen `key` (a key the config lacks reads as a new default screen).
    pub fn from_config(cfg: &Config, key: &str) -> Self {
        let default = ScreenConfig::default();
        let c = cfg.screens.get(key).unwrap_or(&default);
        Self {
            screen: key.to_string(),
            enabled: c.enabled,
            ndi_source: c.video.ndi_source.clone().unwrap_or_default(),
            bandwidth: c.video.bandwidth.name().to_string(),
            library: c.video.library.name().to_string(),
            audio_source: match c.audio.source {
                AudioSource::Ndi => "ndi",
                AudioSource::Off => "off",
            }
            .to_string(),
            sync: match c.audio.sync {
                AudioSync::LowestLatency => "lowest_latency",
                AudioSync::LipSync => "lip_sync",
            }
            .to_string(),
            pcm: c.audio.pcm.clone(),
            latency_ms: c.audio.latency_ms.to_string(),
            gain_db: c.audio.gain_db.to_string(),
            limiter_ceiling_dbfs: c
                .audio
                .limiter_ceiling_dbfs
                .map(|v| v.to_string())
                .unwrap_or_default(),
            card: c.output.card.clone(),
            mode: c.output.mode.clone(),
            cpus: crate::cpus::list_text(cfg.cpus.as_deref()),
        }
    }

    /// The config with these fields as the screen read from key `editing` (in `base`), checked
    /// by the service's own rules: what the form does not show stays as it was, the other
    /// screens are untouched, and a new key moves the screen there. The error names the field.
    pub fn to_config(&self, base: &Config, editing: &str) -> Result<Config, String> {
        let key = self.screen.trim().to_string();
        let at = format!("screens.{key}.");
        let mut cfg = base.clone();
        cfg.cpus = crate::cpus::parse_list(&self.cpus)?;
        let mut c = cfg.screens.remove(editing).unwrap_or_default();
        c.enabled = self.enabled;
        let source = self.ndi_source.trim();
        c.video.ndi_source = (!source.is_empty()).then(|| source.to_string());
        c.video.bandwidth = match self.bandwidth.trim() {
            "full" => VideoBandwidth::Full,
            "preview" => VideoBandwidth::Preview,
            other => {
                return Err(format!(
                    "{at}video.bandwidth {other:?}: expected full or preview"
                ))
            }
        };
        c.video.library = match self.library.trim() {
            "sdk" => VideoLibrary::Sdk,
            "nstack" => VideoLibrary::Nstack,
            other => {
                return Err(format!(
                    "{at}video.library {other:?}: expected sdk or nstack"
                ))
            }
        };
        c.audio.source = match self.audio_source.trim() {
            "ndi" => AudioSource::Ndi,
            "off" => AudioSource::Off,
            other => return Err(format!("{at}audio.source {other:?}: expected ndi or off")),
        };
        c.audio.sync = match self.sync.trim() {
            "lowest_latency" => AudioSync::LowestLatency,
            "lip_sync" => AudioSync::LipSync,
            other => {
                return Err(format!(
                    "{at}audio.sync {other:?}: expected lowest_latency or lip_sync"
                ))
            }
        };
        c.audio.pcm = self.pcm.trim().to_string();
        c.audio.latency_ms = number(&format!("{at}audio.latency_ms"), &self.latency_ms)?;
        c.audio.gain_db = number(&format!("{at}audio.gain_db"), &self.gain_db)?;
        let ceiling = self.limiter_ceiling_dbfs.trim();
        c.audio.limiter_ceiling_dbfs = if ceiling.is_empty() {
            None
        } else {
            Some(number(&format!("{at}audio.limiter_ceiling_dbfs"), ceiling)?)
        };
        c.output.card = self.card.trim().to_string();
        c.output.mode = self.mode.trim().to_string();
        // the screen edited is out of `cfg` here: any key left is another screen's
        if cfg.screens.keys().any(|k| k.eq_ignore_ascii_case(&key)) {
            return Err(format!(
                "screens.{key}: a second screen on the same connector"
            ));
        }
        cfg.screens.insert(key, c);
        cfg.validate()?;
        Ok(cfg)
    }
}

/// The screen the page shows first: the config's first key (`auto` for an empty config).
pub fn first_screen(cfg: &Config) -> String {
    cfg.screens
        .keys()
        .next()
        .cloned()
        .unwrap_or_else(|| crate::AUTO.to_string())
}

/// The key for a screen the page adds: the first connector the box lists that no screen has,
/// else `None` (every port has its screen).
pub fn new_screen(cfg: &Config, sources: &Sources) -> Option<String> {
    sources
        .cards
        .iter()
        .flat_map(|c| &c.connectors)
        .map(|k| &k.name)
        .find(|n| !cfg.screens.keys().any(|k| k.eq_ignore_ascii_case(n)))
        .cloned()
}

/// The config without screen `key` (its port goes dark and is free for a new screen).
pub fn without_screen(cfg: &Config, key: &str) -> Result<Config, String> {
    let mut out = cfg.clone();
    if out.screens.remove(key).is_none() {
        return Err(format!("screens.{key}: no such screen"));
    }
    out.validate()?;
    Ok(out)
}

/// The screens the page offers to edit: the config's keys, then `editing` when it is a new one
/// not saved yet.
pub fn screen_keys(cfg: &Config, editing: &str) -> Vec<String> {
    let mut keys: Vec<String> = cfg.screens.keys().cloned().collect();
    if !keys.iter().any(|k| k == editing) {
        keys.push(editing.to_string());
    }
    keys
}

fn number<T: std::str::FromStr>(field: &str, text: &str) -> Result<T, String> {
    text.trim()
        .parse()
        .map_err(|_| format!("{field} {:?}: not a number", text.trim()))
}

/// The values the page offers as suggestions for its text fields, from `GET /api/sources`. A
/// field still takes any text: the box may see a source the listing missed, or none yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picks {
    pub ndi: Vec<String>,
    pub pcms: Vec<String>,
    /// `auto`, then each card.
    pub cards: Vec<String>,
    /// `auto`, then the connectors of the chosen card (of every card while it is `auto`).
    pub connectors: Vec<String>,
    /// `auto`, then the modes of the chosen connector (of every listed connector while it is
    /// `auto`), each once.
    pub modes: Vec<String>,
}

/// The suggestions for a form whose card and connector fields read `card` and `connector`.
pub fn picks(sources: &Sources, card: &str, connector: &str) -> Picks {
    let (card, connector) = (card.trim(), connector.trim());
    let cards = sources
        .cards
        .iter()
        .filter(|c| card == "auto" || card.is_empty() || c.path == card);
    let mut connectors = vec!["auto".to_string()];
    let mut modes = vec!["auto".to_string()];
    for c in cards {
        for k in &c.connectors {
            if !connectors.contains(&k.name) {
                connectors.push(k.name.clone());
            }
            if connector == "auto" || connector.is_empty() || k.name == connector {
                for m in &k.modes {
                    if !modes.contains(m) {
                        modes.push(m.clone());
                    }
                }
            }
        }
    }
    Picks {
        ndi: sources.ndi.iter().map(|s| s.name.clone()).collect(),
        pcms: sources.pcms.clone(),
        cards: std::iter::once("auto".to_string())
            .chain(sources.cards.iter().map(|c| c.path.clone()))
            .collect(),
        connectors,
        modes,
    }
}

/// What a save's reply means for the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    /// Applied; the reply's ETag is the new revision.
    Applied,
    /// Another editor (dcontroller) changed the config since the page read it (412): the page
    /// reloads the saved config and says so; the user makes the change again.
    Stale(String),
    /// Refused (the service's error line).
    Refused(String),
}

/// A save's reply, from its HTTP status and body.
pub fn saved(status: u16, body: &str) -> Saved {
    if (200..300).contains(&status) {
        return Saved::Applied;
    }
    let error = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_string))
        .unwrap_or_else(|| format!("HTTP {status}: {body}"));
    if status == 412 {
        Saved::Stale(format!(
            "Not saved: the config was changed elsewhere (dcontroller?) since this page read it. \
             The form now shows the saved config; make the change again. ({error})"
        ))
    } else {
        Saved::Refused(error)
    }
}

/// What the picture travels as (vstack#51): the receiver's pixel format and stream, the
/// source's frame size (one other than the output's is drawn scaled), and the output's buffer
/// format; each part only while it is known, empty when none is.
pub fn formats(s: &crate::ScreenStatus) -> String {
    let ndi = s
        .ndi_color
        .as_deref()
        .zip(s.ndi_bandwidth)
        .map(|(c, b)| format!("NDI {c}, {} stream", b.name()));
    let frame = s.ndi_frame.as_deref().map(|f| format!("frame {f}"));
    let out = s.output_format.as_deref().map(|f| format!("output {f}"));
    [ndi, frame, out]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// One health figure as the page shows it: `-` while nothing is measured.
pub fn rate(v: f64) -> String {
    if v.is_finite() {
        format!("{v:.1}")
    } else {
        "-".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config of the one screen `key`, changed by `f`.
    fn one(key: &str, f: impl FnOnce(&mut ScreenConfig)) -> Config {
        let mut c = ScreenConfig::default();
        f(&mut c);
        Config {
            version: crate::CONFIG_VERSION,
            cpus: None,
            screens: [(key.to_string(), c)].into(),
        }
    }

    #[test]
    fn a_config_round_trips_through_the_form() {
        let c = one("HDMI-A-1", |c| {
            c.video.ndi_source = Some("STRIH-SNV (program)".into());
            c.audio.source = AudioSource::Off;
            c.audio.gain_db = 24.5;
            c.audio.limiter_ceiling_dbfs = None;
            c.audio.sync = AudioSync::LipSync;
            c.video.bandwidth = VideoBandwidth::Preview;
            c.video.library = VideoLibrary::Nstack;
            c.output.mode = "1920x1080@50".into();
            c.enabled = false;
        });
        let f = Form::from_config(&c, "HDMI-A-1");
        assert_eq!(f.screen, "HDMI-A-1");
        assert!(!f.enabled);
        assert_eq!(f.sync, "lip_sync");
        assert_eq!(f.bandwidth, "preview");
        assert_eq!(f.library, "nstack");
        assert_eq!(f.ndi_source, "STRIH-SNV (program)");
        assert_eq!(f.audio_source, "off");
        assert_eq!(f.gain_db, "24.5");
        assert_eq!(f.limiter_ceiling_dbfs, "");
        assert_eq!(f.to_config(&c, "HDMI-A-1"), Ok(c));
        let d = Config::default();
        let f = Form::from_config(&d, "auto");
        assert_eq!(
            (f.ndi_source.as_str(), f.audio_source.as_str()),
            ("", "ndi")
        );
        assert!(f.enabled);
        assert_eq!(f.limiter_ceiling_dbfs, "-1");
        assert_eq!(f.sync, "lowest_latency");
        assert_eq!(f.bandwidth, "full");
        assert_eq!(f.library, "sdk");
        assert_eq!(f.to_config(&d, "auto"), Ok(d));
        let off = one("auto", |c| c.audio.source = AudioSource::Off);
        assert_eq!(Form::from_config(&off, "auto").audio_source, "off");
    }

    /// vstack#67: the form edits one screen; the others stay, a new key moves it, and a key
    /// the config lacks is a new screen.
    #[test]
    fn the_form_edits_one_screen_and_leaves_the_others() {
        let mut base = one("HDMI-A-1", |c| c.video.ndi_source = Some("A".into()));
        base.screens.insert("HDMI-A-2".into(), {
            let mut c = ScreenConfig::default();
            c.video.ndi_source = Some("B".into());
            c
        });
        let mut f = Form::from_config(&base, "HDMI-A-2");
        assert_eq!(f.ndi_source, "B");
        f.ndi_source = "C".into();
        let got = f.to_config(&base, "HDMI-A-2").unwrap();
        assert_eq!(got.screens["HDMI-A-1"], base.screens["HDMI-A-1"]);
        assert_eq!(
            got.screens["HDMI-A-2"].video.ndi_source.as_deref(),
            Some("C")
        );
        // a new key moves the screen
        f.screen = " HDMI-A-3 ".into();
        let moved = f.to_config(&base, "HDMI-A-2").unwrap();
        assert_eq!(
            moved.screens.keys().collect::<Vec<_>>(),
            ["HDMI-A-1", "HDMI-A-3"]
        );
        assert_eq!(
            moved.screens["HDMI-A-3"].video.ndi_source.as_deref(),
            Some("C")
        );
        // never onto another screen's connector, in any case
        f.screen = "hdmi-a-1".into();
        assert_eq!(
            f.to_config(&base, "HDMI-A-2").unwrap_err(),
            "screens.hdmi-a-1: a second screen on the same connector"
        );
        // the exact key is never a silent overwrite of the other screen
        f.screen = "HDMI-A-1".into();
        assert_eq!(
            f.to_config(&base, "HDMI-A-2").unwrap_err(),
            "screens.HDMI-A-1: a second screen on the same connector"
        );
        // a key the config lacks reads as a new default screen, and saves as one more
        let new = Form::from_config(&base, "HDMI-A-3");
        assert_eq!(
            (new.screen.as_str(), new.ndi_source.as_str()),
            ("HDMI-A-3", "")
        );
        let added = new.to_config(&base, "HDMI-A-3").unwrap();
        assert_eq!(added.screens.len(), 3);
        assert_eq!(added.screens["HDMI-A-3"], ScreenConfig::default());
        assert_eq!(first_screen(&base), "HDMI-A-1");
        assert_eq!(
            first_screen(&Config {
                version: 2,
                cpus: None,
                screens: Default::default()
            }),
            "auto"
        );
    }

    #[test]
    fn a_new_screen_takes_the_first_connector_no_screen_has() {
        let s = sources();
        let base = one("hdmi-a-1", |_| {});
        assert_eq!(new_screen(&base, &s).as_deref(), Some("DP-1"));
        let mut all = base.clone();
        for k in ["DP-1", "HDMI-A-2"] {
            all.screens.insert(k.into(), ScreenConfig::default());
        }
        assert_eq!(new_screen(&all, &s), None);
        assert_eq!(new_screen(&base, &Sources::default()), None);
    }

    #[test]
    fn a_screen_is_removed_by_key_and_a_new_one_is_offered_until_saved() {
        let mut two = one("HDMI-A-1", |_| {});
        two.screens
            .insert("HDMI-A-2".into(), ScreenConfig::default());
        let left = without_screen(&two, "HDMI-A-1").unwrap();
        assert_eq!(left.screens.keys().collect::<Vec<_>>(), ["HDMI-A-2"]);
        assert_eq!(
            without_screen(&two, "DP-9").unwrap_err(),
            "screens.DP-9: no such screen"
        );
        let none = without_screen(&left, "HDMI-A-2").unwrap();
        assert!(none.screens.is_empty(), "every port dark is a valid config");
        assert_eq!(screen_keys(&two, "HDMI-A-2"), ["HDMI-A-1", "HDMI-A-2"]);
        assert_eq!(screen_keys(&two, "DP-1"), ["HDMI-A-1", "HDMI-A-2", "DP-1"]);
        assert_eq!(first_screen(&none), "auto");
        assert_eq!(first_screen(&two), "HDMI-A-1");
    }

    #[test]
    fn the_fields_are_trimmed_and_blank_means_default_or_none() {
        let base = Config::default();
        let mut f = Form::from_config(&base, "auto");
        f.ndi_source = "  ".into();
        f.limiter_ceiling_dbfs = " ".into();
        f.gain_db = " 6 ".into();
        f.mode = " 1280x720@50 ".into();
        f.pcm = " hdmi:CARD=PCH,DEV=0 ".into();
        f.card = " /dev/dri/card1 ".into();
        f.screen = " HDMI-A-2 ".into();
        f.latency_ms = " 80 ".into();
        f.audio_source = " off ".into();
        f.sync = " lip_sync ".into();
        f.bandwidth = " preview ".into();
        f.library = " nstack ".into();
        let cfg = f.to_config(&base, "auto").unwrap();
        assert_eq!(cfg.screens.keys().collect::<Vec<_>>(), ["HDMI-A-2"]);
        let c = &cfg.screens["HDMI-A-2"];
        assert_eq!(c.video.bandwidth, VideoBandwidth::Preview);
        assert_eq!(c.video.library, VideoLibrary::Nstack);
        assert_eq!(c.audio.sync, AudioSync::LipSync);
        assert_eq!(c.video.ndi_source, None);
        assert_eq!(c.audio.limiter_ceiling_dbfs, None);
        assert_eq!(c.audio.gain_db, 6.0);
        assert_eq!(c.audio.latency_ms, 80);
        assert_eq!(c.audio.source, AudioSource::Off);
        assert_eq!(c.audio.pcm, "hdmi:CARD=PCH,DEV=0");
        assert_eq!(
            (c.output.card.as_str(), c.output.mode.as_str()),
            ("/dev/dri/card1", "1280x720@50")
        );
    }

    /// vstack#51: the box's CPU set is one text field, whatever screen the form edits; it
    /// round-trips, blank is null, and a bad one is refused by name.
    #[test]
    fn the_cpu_cores_field_is_the_boxs_and_round_trips() {
        let mut base = one("HDMI-A-1", |_| {});
        base.screens
            .insert("HDMI-A-2".into(), ScreenConfig::default());
        base.cpus = Some(vec![0, 1, 3]);
        for key in ["HDMI-A-1", "HDMI-A-2"] {
            let f = Form::from_config(&base, key);
            assert_eq!(f.cpus, "0-1,3", "{key}");
            assert_eq!(f.to_config(&base, key), Ok(base.clone()));
        }
        let mut f = Form::from_config(&base, "HDMI-A-2");
        f.cpus = " 0-1 ".into();
        let got = f.to_config(&base, "HDMI-A-2").unwrap();
        assert_eq!(got.cpus, Some(vec![0, 1]));
        assert_eq!(got.screens, base.screens, "the screens are untouched");
        f.cpus = " ".into();
        assert_eq!(f.to_config(&base, "HDMI-A-2").unwrap().cpus, None);
        assert_eq!(Form::from_config(&Config::default(), "auto").cpus, "");
        for (text, want) in [
            ("0-x", "cpus \"0-x\": expected core numbers"),
            ("2-1", "cpus \"2-1\": the range 2-1 runs high to low"),
            ("0,0", "cpus: core 0 listed twice"),
            ("1024", "cpus \"1024\": core 1024 outside 0..1023"),
        ] {
            f.cpus = text.into();
            let e = f.to_config(&base, "HDMI-A-2").unwrap_err();
            assert!(e.starts_with(want), "{text}: {e}");
        }
    }

    #[test]
    fn the_formats_line_names_what_is_known() {
        let mut s = crate::ScreenStatus::default();
        // a status from before v0.1.39 has none of the three
        assert_eq!(formats(&s), "");
        s.output_format = Some("UYVY".into());
        assert_eq!(formats(&s), "output UYVY");
        s.ndi_color = Some("UYVY_BGRA".into());
        // a colour without its stream is not shown half
        assert_eq!(formats(&s), "output UYVY");
        s.ndi_bandwidth = Some(VideoBandwidth::Preview);
        assert_eq!(formats(&s), "NDI UYVY_BGRA, preview stream · output UYVY");
        s.output_format = None;
        assert_eq!(formats(&s), "NDI UYVY_BGRA, preview stream");
        // the source's frame size, between the two (it tells a scaled draw)
        s.ndi_frame = Some("1280x720".into());
        s.output_format = Some("UYVY".into());
        assert_eq!(
            formats(&s),
            "NDI UYVY_BGRA, preview stream · frame 1280x720 · output UYVY"
        );
        s.ndi_color = None;
        assert_eq!(formats(&s), "frame 1280x720 · output UYVY");
    }

    #[test]
    fn each_bad_field_is_named() {
        let base = Config::default();
        type Break = fn(&mut Form);
        let cases: [(&str, Break); 10] = [
            ("video.library", |f| f.library = "ndi".into()),
            ("video.bandwidth", |f| f.bandwidth = "lowest".into()),
            ("audio.source", |f| f.audio_source = "loud".into()),
            ("audio.sync", |f| f.sync = "fast".into()),
            ("audio.latency_ms", |f| f.latency_ms = "fast".into()),
            ("audio.gain_db", |f| f.gain_db = "x".into()),
            ("audio.limiter_ceiling_dbfs", |f| {
                f.limiter_ceiling_dbfs = "y".into()
            }),
            ("output.mode", |f| f.mode = "1080p".into()),
            ("audio.gain_db 41", |f| f.gain_db = "41".into()),
            ("audio.source \"dante\"", |f| {
                f.audio_source = "dante".into()
            }),
        ];
        for (field, break_it) in cases {
            let mut f = Form::from_config(&base, "auto");
            break_it(&mut f);
            let err = f.to_config(&base, "auto").unwrap_err();
            let want = format!("screens.auto.{field}");
            assert!(err.starts_with(&want), "{want}: {err}");
        }
    }

    fn sources() -> Sources {
        use crate::{CardInfo, ConnectorInfo, NdiSource};
        let k = |name: &str, modes: &[&str]| ConnectorInfo {
            name: name.into(),
            connected: true,
            modes: modes.iter().map(|m| m.to_string()).collect(),
        };
        Sources {
            ndi: vec![NdiSource {
                name: "STRIH-SNV (program)".into(),
                address: None,
            }],
            pcms: vec!["default".into(), "hdmi:CARD=PCH,DEV=0".into()],
            cards: vec![
                CardInfo {
                    path: "/dev/dri/card0".into(),
                    connectors: vec![
                        k("HDMI-A-1", &["1920x1080@50", "1280x720@50"]),
                        k("DP-1", &["1920x1080@50", "3840x2160@30"]),
                    ],
                },
                CardInfo {
                    path: "/dev/dri/card1".into(),
                    connectors: vec![k("HDMI-A-2", &["1024x768@60"])],
                },
            ],
            errors: vec![],
        }
    }

    #[test]
    fn picks_follow_the_chosen_card_and_connector() {
        let s = sources();
        let all = picks(&s, "auto", "auto");
        assert_eq!(all.ndi, ["STRIH-SNV (program)"]);
        assert_eq!(all.pcms, ["default", "hdmi:CARD=PCH,DEV=0"]);
        assert_eq!(all.cards, ["auto", "/dev/dri/card0", "/dev/dri/card1"]);
        assert_eq!(all.connectors, ["auto", "HDMI-A-1", "DP-1", "HDMI-A-2"]);
        assert_eq!(
            all.modes,
            [
                "auto",
                "1920x1080@50",
                "1280x720@50",
                "3840x2160@30",
                "1024x768@60"
            ]
        );
        let card0 = picks(&s, " /dev/dri/card0 ", "");
        assert_eq!(card0.connectors, ["auto", "HDMI-A-1", "DP-1"]);
        assert_eq!(card0.modes.len(), 4);
        let dp = picks(&s, "/dev/dri/card0", " DP-1 ");
        assert_eq!(dp.modes, ["auto", "1920x1080@50", "3840x2160@30"]);
        let none = picks(&s, "/dev/dri/card9", "auto");
        assert_eq!(
            (none.connectors, none.modes),
            (vec!["auto".to_string()], vec!["auto".to_string()])
        );
        assert_eq!(picks(&Sources::default(), "auto", "auto").cards, ["auto"]);
    }

    #[test]
    fn a_save_reply_is_applied_stale_or_refused() {
        assert_eq!(saved(200, "{}"), Saved::Applied);
        assert_eq!(saved(204, ""), Saved::Applied);
        let Saved::Stale(m) = saved(412, r#"{"error":"config changed since it was read"}"#) else {
            panic!("412 is stale")
        };
        assert!(
            m.contains("changed elsewhere") && m.contains("config changed since it was read"),
            "{m}"
        );
        assert_eq!(
            saved(400, r#"{"error":"audio.gain_db 41: above 40"}"#),
            Saved::Refused("audio.gain_db 41: above 40".into())
        );
        assert_eq!(saved(500, "boom"), Saved::Refused("HTTP 500: boom".into()));
        assert_eq!(saved(300, "x"), Saved::Refused("HTTP 300: x".into()));
        assert_eq!(saved(199, "x"), Saved::Refused("HTTP 199: x".into()));
    }

    #[test]
    fn a_rate_shows_one_decimal_or_a_dash() {
        assert_eq!(rate(50.0), "50.0");
        assert_eq!(rate(49.96), "50.0");
        assert_eq!(rate(f64::NAN), "-");
        assert_eq!(rate(f64::INFINITY), "-");
    }
}
