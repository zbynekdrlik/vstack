//! The one declared config (vstack#51): what to show, what to play, where. JSON, the shape
//! camera-box #1574 designed for its display service (version, video, audio, output), with the
//! fbdev device replaced by a KMS card. Read at start, replaced live over `PUT /api/config`.

use serde::{Deserialize, Serialize};

/// The config format this build reads.
pub const CONFIG_VERSION: u32 = 1;

/// Bounds of a fixed `WxH@Hz` mode. A converter may lie in its EDID, so any mode inside these is
/// allowed; outside them is a typo, never a real sink (camera-box #1574).
pub const MODE_MIN_WIDTH: u32 = 320;
pub const MODE_MAX_WIDTH: u32 = 7680;
pub const MODE_MIN_HEIGHT: u32 = 240;
pub const MODE_MAX_HEIGHT: u32 = 4320;
pub const MODE_MIN_HZ: u32 = 1;
pub const MODE_MAX_HZ: u32 = 240;

/// Gain bounds (dB): a source can arrive at ~-33 dBFS, so up to +40 dB of make-up gain.
pub const GAIN_MIN_DB: f32 = -60.0;
pub const GAIN_MAX_DB: f32 = 40.0;
/// Limiter ceiling bounds (dBFS).
pub const CEILING_MIN_DBFS: f32 = -20.0;
pub const CEILING_MAX_DBFS: f32 = 0.0;
/// Audio latency bounds (ms): the device buffer the output keeps.
pub const LATENCY_MIN_MS: u32 = 5;
pub const LATENCY_MAX_MS: u32 = 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub video: VideoSettings,
    #[serde(default)]
    pub audio: AudioSettings,
    #[serde(default)]
    pub output: OutputSettings,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            video: VideoSettings::default(),
            audio: AudioSettings::default(),
            output: OutputSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoSettings {
    /// An NDI source's exact name (a pin: never a substring, never another), or `None` = the
    /// fleet default through av-ndi's preview resolver (camera-box #1362/#1431).
    #[serde(default)]
    pub ndi_source: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AudioSource {
    /// The sound of the NDI connection the picture comes from.
    #[default]
    Ndi,
    /// A Dante channel through dstack's dlisten: declared (camera-box #1574's schema), refused
    /// until it is built (a later step of vstack#51) instead of playing silence.
    Dante,
    /// No sound.
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSettings {
    #[serde(default)]
    pub source: AudioSource,
    /// `<device>:<channel>` for the Dante source (kept for camera-box #1574's schema).
    #[serde(default)]
    pub dante_channel: Option<String>,
    /// The ALSA playback device, by name. A pin: a missing device plays nothing, never another.
    #[serde(default = "default_pcm")]
    pub pcm: String,
    #[serde(default = "default_latency_ms")]
    pub latency_ms: u32,
    /// Make-up gain before the limiter (dB).
    #[serde(default)]
    pub gain_db: f32,
    /// The peak limiter's ceiling (dBFS); `None` = no limiter.
    #[serde(default = "default_ceiling")]
    pub limiter_ceiling_dbfs: Option<f32>,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            source: AudioSource::default(),
            dante_channel: None,
            pcm: default_pcm(),
            latency_ms: default_latency_ms(),
            gain_db: 0.0,
            limiter_ceiling_dbfs: default_ceiling(),
        }
    }
}

fn default_pcm() -> String {
    "default".to_string()
}

fn default_latency_ms() -> u32 {
    60
}

fn default_ceiling() -> Option<f32> {
    Some(-1.0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSettings {
    /// The DRM card: `auto` (the first card with a connected connector) or a path such as
    /// `/dev/dri/card0`.
    #[serde(default = "auto")]
    pub card: String,
    /// The DRM connector: `auto` (the first connected one) or a name such as `HDMI-A-1`.
    #[serde(default = "auto")]
    pub connector: String,
    /// `auto` (the connector's preferred mode) or `WxH@Hz`, e.g. `1920x1080@50`.
    #[serde(default = "auto")]
    pub mode: String,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            card: auto(),
            connector: auto(),
            mode: auto(),
        }
    }
}

fn auto() -> String {
    "auto".to_string()
}

/// `auto` or a DRM card node `/dev/dri/card<N>`.
pub fn is_card(s: &str) -> bool {
    s == "auto"
        || s.strip_prefix("/dev/dri/card")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// A fixed output mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

/// `auto` -> `None`; `WxH@Hz` inside the mode bounds -> the mode.
pub fn parse_output_mode(s: &str) -> Result<Option<OutputMode>, String> {
    if s == "auto" {
        return Ok(None);
    }
    let bad = || format!("mode {s:?}: expected \"auto\" or \"WxH@Hz\" (e.g. \"1920x1080@50\")");
    let (size, hz) = s.split_once('@').ok_or_else(bad)?;
    let (w, h) = size.split_once('x').ok_or_else(bad)?;
    let num = |t: &str| -> Result<u32, String> {
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        t.parse::<u32>().map_err(|_| bad())
    };
    let mode = OutputMode {
        width: num(w)?,
        height: num(h)?,
        refresh_hz: num(hz)?,
    };
    if !(MODE_MIN_WIDTH..=MODE_MAX_WIDTH).contains(&mode.width)
        || !(MODE_MIN_HEIGHT..=MODE_MAX_HEIGHT).contains(&mode.height)
        || !(MODE_MIN_HZ..=MODE_MAX_HZ).contains(&mode.refresh_hz)
    {
        return Err(format!(
            "mode {s:?}: outside {MODE_MIN_WIDTH}..{MODE_MAX_WIDTH} x \
             {MODE_MIN_HEIGHT}..{MODE_MAX_HEIGHT} @ {MODE_MIN_HZ}..{MODE_MAX_HZ}"
        ));
    }
    Ok(Some(mode))
}

impl Config {
    /// A change from `self` to `new` the NDI input must reconnect for.
    pub fn reconnects(&self, new: &Config) -> bool {
        self.video != new.video
    }

    /// A change from `self` to `new` the sound must be rebuilt for (its device, gain, limiter);
    /// a picture-only change keeps it playing.
    pub fn reconfigures_sound(&self, new: &Config) -> bool {
        self.audio != new.audio
    }

    /// A change from `self` to `new` the HDMI output must be reopened for.
    pub fn reconfigures_picture(&self, new: &Config) -> bool {
        self.output != new.output
    }

    /// Read the config file at `path`; a missing file is the defaults (saved there on the first
    /// `PUT /api/config`).
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_json(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::warn!("config {} missing: running on the defaults", path.display());
                Ok(Self::default())
            }
            Err(e) => Err(format!("reading {}: {e}", path.display())),
        }
    }

    /// Parse and validate a config file's text.
    pub fn from_json(s: &str) -> Result<Self, String> {
        let cfg: Self = serde_json::from_str(s).map_err(|e| format!("config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// The pretty JSON a config file holds.
    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("a config always serializes");
        s.push('\n');
        s
    }

    /// Every rule a config must meet; the message names the field.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != CONFIG_VERSION {
            return Err(format!(
                "version {}: this build reads version {CONFIG_VERSION}",
                self.version
            ));
        }
        if matches!(self.video.ndi_source.as_deref(), Some(s) if s.trim().is_empty()) {
            return Err("video.ndi_source: empty (use null for the fleet default source)".into());
        }
        let a = &self.audio;
        if a.source == AudioSource::Dante {
            return Err(
                "audio.source dante: not built yet (vstack#51: the Dante source through dstack's \
                 dlisten comes later); use ndi or off"
                    .into(),
            );
        }
        if a.source != AudioSource::Off && a.pcm.trim().is_empty() {
            return Err("audio.pcm: empty (an ALSA playback device)".into());
        }
        if !(LATENCY_MIN_MS..=LATENCY_MAX_MS).contains(&a.latency_ms) {
            return Err(format!(
                "audio.latency_ms {}: outside {LATENCY_MIN_MS}..{LATENCY_MAX_MS}",
                a.latency_ms
            ));
        }
        if !(GAIN_MIN_DB..=GAIN_MAX_DB).contains(&a.gain_db) {
            return Err(format!(
                "audio.gain_db {}: outside {GAIN_MIN_DB}..{GAIN_MAX_DB}",
                a.gain_db
            ));
        }
        if let Some(c) = a.limiter_ceiling_dbfs {
            if !(CEILING_MIN_DBFS..=CEILING_MAX_DBFS).contains(&c) {
                return Err(format!(
                    "audio.limiter_ceiling_dbfs {c}: outside {CEILING_MIN_DBFS}..{CEILING_MAX_DBFS}"
                ));
            }
        }
        let o = &self.output;
        if !is_card(&o.card) {
            // The service opens it read-write as root: only a DRM card node, never any path.
            return Err(format!(
                "output.card {:?}: expected \"auto\" or /dev/dri/cardN",
                o.card
            ));
        }
        if o.connector.trim().is_empty() {
            return Err("output.connector: empty (use \"auto\" or a DRM connector name)".into());
        }
        parse_output_mode(&o.mode).map_err(|e| format!("output.{e}"))?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
