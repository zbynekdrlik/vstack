//! The UI's config form (vstack#51), as plain text fields: built from a [`Config`], turned back
//! into one with each field's own error. Pure, so `cargo test` covers what the page does.

use crate::{AudioSource, AudioSync, Config, Sources, VideoBandwidth};

/// The form's fields, as the page edits them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    /// Empty = the fleet default source.
    pub ndi_source: String,
    /// `full` or `preview` (vstack#51).
    pub bandwidth: String,
    /// `ndi`, `off` (or `dante`, which the service refuses until it is built).
    pub audio_source: String,
    /// `lowest_latency` or `lip_sync`.
    pub sync: String,
    pub pcm: String,
    pub latency_ms: String,
    pub gain_db: String,
    /// Empty = no limiter.
    pub limiter_ceiling_dbfs: String,
    pub card: String,
    pub connector: String,
    pub mode: String,
}

impl Form {
    pub fn from_config(c: &Config) -> Self {
        Self {
            ndi_source: c.video.ndi_source.clone().unwrap_or_default(),
            bandwidth: c.video.bandwidth.name().to_string(),
            audio_source: match c.audio.source {
                AudioSource::Ndi => "ndi",
                AudioSource::Dante => "dante",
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
            connector: c.output.connector.clone(),
            mode: c.output.mode.clone(),
        }
    }

    /// The config these fields describe, on top of `base` (what the form does not show stays as
    /// it was), checked by the service's own rules. The error names the field.
    pub fn to_config(&self, base: &Config) -> Result<Config, String> {
        let mut c = base.clone();
        let source = self.ndi_source.trim();
        c.video.ndi_source = (!source.is_empty()).then(|| source.to_string());
        c.video.bandwidth = match self.bandwidth.trim() {
            "full" => VideoBandwidth::Full,
            "preview" => VideoBandwidth::Preview,
            other => {
                return Err(format!(
                    "video.bandwidth {other:?}: expected full or preview"
                ))
            }
        };
        c.audio.source = match self.audio_source.trim() {
            "ndi" => AudioSource::Ndi,
            "dante" => AudioSource::Dante,
            "off" => AudioSource::Off,
            other => return Err(format!("audio.source {other:?}: expected ndi or off")),
        };
        c.audio.sync = match self.sync.trim() {
            "lowest_latency" => AudioSync::LowestLatency,
            "lip_sync" => AudioSync::LipSync,
            other => {
                return Err(format!(
                    "audio.sync {other:?}: expected lowest_latency or lip_sync"
                ))
            }
        };
        c.audio.pcm = self.pcm.trim().to_string();
        c.audio.latency_ms = number("audio.latency_ms", &self.latency_ms)?;
        c.audio.gain_db = number("audio.gain_db", &self.gain_db)?;
        let ceiling = self.limiter_ceiling_dbfs.trim();
        c.audio.limiter_ceiling_dbfs = if ceiling.is_empty() {
            None
        } else {
            Some(number("audio.limiter_ceiling_dbfs", ceiling)?)
        };
        c.output.card = self.card.trim().to_string();
        c.output.connector = self.connector.trim().to_string();
        c.output.mode = self.mode.trim().to_string();
        c.validate()?;
        Ok(c)
    }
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

/// What the picture travels as (vstack#51): the receiver's pixel format and stream, and the
/// output's buffer format; each part only while it is known, empty when neither is.
pub fn formats(s: &crate::Status) -> String {
    let ndi = s
        .ndi_color
        .as_deref()
        .zip(s.ndi_bandwidth)
        .map(|(c, b)| format!("NDI {c}, {} stream", b.name()));
    let out = s.output_format.as_deref().map(|f| format!("output {f}"));
    [ndi, out]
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

    #[test]
    fn a_config_round_trips_through_the_form() {
        let mut c = Config::default();
        c.video.ndi_source = Some("STRIH-SNV (program)".into());
        c.audio.source = AudioSource::Off;
        c.audio.gain_db = 24.5;
        c.audio.limiter_ceiling_dbfs = None;
        c.audio.sync = AudioSync::LipSync;
        c.video.bandwidth = VideoBandwidth::Preview;
        c.output.mode = "1920x1080@50".into();
        let f = Form::from_config(&c);
        assert_eq!(f.sync, "lip_sync");
        assert_eq!(f.bandwidth, "preview");
        assert_eq!(f.ndi_source, "STRIH-SNV (program)");
        assert_eq!(f.audio_source, "off");
        assert_eq!(f.gain_db, "24.5");
        assert_eq!(f.limiter_ceiling_dbfs, "");
        assert_eq!(f.to_config(&Config::default()), Ok(c));
        let d = Config::default();
        let f = Form::from_config(&d);
        assert_eq!(
            (f.ndi_source.as_str(), f.audio_source.as_str()),
            ("", "ndi")
        );
        assert_eq!(f.limiter_ceiling_dbfs, "-1");
        assert_eq!(f.sync, "lowest_latency");
        assert_eq!(f.bandwidth, "full");
        assert_eq!(f.to_config(&d), Ok(d));
        let mut dante = Config::default();
        dante.audio.source = AudioSource::Dante;
        assert_eq!(Form::from_config(&dante).audio_source, "dante");
    }

    #[test]
    fn the_fields_are_trimmed_and_blank_means_default_or_none() {
        let mut f = Form::from_config(&Config::default());
        f.ndi_source = "  ".into();
        f.limiter_ceiling_dbfs = " ".into();
        f.gain_db = " 6 ".into();
        f.mode = " 1280x720@50 ".into();
        f.pcm = " hdmi:CARD=PCH,DEV=0 ".into();
        f.card = " /dev/dri/card1 ".into();
        f.connector = " HDMI-A-2 ".into();
        f.latency_ms = " 80 ".into();
        f.audio_source = " off ".into();
        f.sync = " lip_sync ".into();
        f.bandwidth = " preview ".into();
        let c = f.to_config(&Config::default()).unwrap();
        assert_eq!(c.video.bandwidth, VideoBandwidth::Preview);
        assert_eq!(c.audio.sync, AudioSync::LipSync);
        assert_eq!(c.video.ndi_source, None);
        assert_eq!(c.audio.limiter_ceiling_dbfs, None);
        assert_eq!(c.audio.gain_db, 6.0);
        assert_eq!(c.audio.latency_ms, 80);
        assert_eq!(c.audio.source, AudioSource::Off);
        assert_eq!(c.audio.pcm, "hdmi:CARD=PCH,DEV=0");
        assert_eq!(
            (
                c.output.card.as_str(),
                c.output.connector.as_str(),
                c.output.mode.as_str()
            ),
            ("/dev/dri/card1", "HDMI-A-2", "1280x720@50")
        );
    }

    #[test]
    fn the_formats_line_names_what_is_known() {
        let mut s: crate::Status = serde_json::from_value(serde_json::json!({
            "app": "vdisplay", "version": "0", "run_id": "r", "health": "ok", "problems": [],
            "config": Config::default(), "config_error": null, "ndi_connected": false,
            "ndi_source_name": null, "totals": crate::Totals::default(),
            "rates": crate::Rates::default(), "av_offset_ms": 0.0,
            "limiter_reduction_db": 0.0, "listing_busy_s": null, "window": null
        }))
        .unwrap();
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
    }

    #[test]
    fn each_bad_field_is_named() {
        let base = Config::default();
        type Break = fn(&mut Form);
        let cases: [(&str, Break); 9] = [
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
            ("audio.source dante", |f| f.audio_source = "dante".into()),
        ];
        for (field, break_it) in cases {
            let mut f = Form::from_config(&base);
            break_it(&mut f);
            let err = f.to_config(&base).unwrap_err();
            assert!(err.starts_with(field), "{field}: {err}");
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
