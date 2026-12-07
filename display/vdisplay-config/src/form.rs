//! The UI's config form (vstack#51), as plain text fields: built from a [`Config`], turned back
//! into one with each field's own error. Pure, so `cargo test` covers what the page does.

use crate::{AudioSource, Config};

/// The form's fields, as the page edits them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    /// Empty = the fleet default source.
    pub ndi_source: String,
    /// `ndi`, `off` (or `dante`, which the service refuses until it is built).
    pub audio_source: String,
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
            audio_source: match c.audio.source {
                AudioSource::Ndi => "ndi",
                AudioSource::Dante => "dante",
                AudioSource::Off => "off",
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
        c.audio.source = match self.audio_source.trim() {
            "ndi" => AudioSource::Ndi,
            "dante" => AudioSource::Dante,
            "off" => AudioSource::Off,
            other => return Err(format!("audio.source {other:?}: expected ndi or off")),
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
        c.output.mode = "1920x1080@50".into();
        let f = Form::from_config(&c);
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
        let c = f.to_config(&Config::default()).unwrap();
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
    fn each_bad_field_is_named() {
        let base = Config::default();
        type Break = fn(&mut Form);
        let cases: [(&str, Break); 7] = [
            ("audio.source", |f| f.audio_source = "loud".into()),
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

    #[test]
    fn a_rate_shows_one_decimal_or_a_dash() {
        assert_eq!(rate(50.0), "50.0");
        assert_eq!(rate(49.96), "50.0");
        assert_eq!(rate(f64::NAN), "-");
        assert_eq!(rate(f64::INFINITY), "-");
    }
}
