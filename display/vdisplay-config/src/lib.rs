//! vdisplay's config and status (vstack#51), shared by the service and its WASM UI: plain serde,
//! no I/O. The one declared config says what to show, what to play, where: JSON, the shape
//! camera-box #1574 designed for its display service (version, video, audio, output), with the
//! fbdev device replaced by a KMS card. Read at start, replaced live over `PUT /api/config`.

pub mod cpus;
pub mod form;
pub mod health;
// The rig-service contract v2 (vstack#75), shared with the camera-box capture program (vstack#91).
pub use rig_service as rig;
pub mod schema;
pub mod usage;

pub use health::{
    judge, judge_screen, Health, HealthWindow, WindowRing, HEALTH_WINDOW_PERIODS, LISTING_WAIT_S,
};
pub use schema::config_schema;

use serde::{Deserialize, Serialize};

/// A text with nothing but spaces: Unicode White_Space and U+FEFF, exactly the characters the
/// schema's `[^\s\u0085]` pattern (ECMA `\s` and NEL) counts as space, so the form and the
/// service refuse the same names.
pub fn blank(s: &str) -> bool {
    s.chars().all(|c| c.is_whitespace() || c == '\u{feff}')
}

/// The config format this build writes (vstack#67: one screen per HDMI output). Version 1, the
/// one-screen file of v0.1.30..v0.1.40, is still read: it loads as the one screen of its
/// `output.connector`, and the next save writes version 2.
pub const CONFIG_VERSION: u32 = 2;
/// The one-screen format before vstack#67.
pub const CONFIG_VERSION_V1: u32 = 1;
/// The most screens a config holds (a box has a few HDMI outputs; a typo never makes 100).
pub const MAX_SCREENS: usize = 8;
/// The screen key that takes the first connected connector no other screen drives.
pub const AUTO: &str = "auto";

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

/// The whole config (vstack#67): one screen per HDMI output, keyed by its DRM connector's name
/// (any case, e.g. `HDMI-A-1`) or `auto`. A map, not a list: a screen IS a port (dcontroller
/// shows a row per connector, vstack#67), and its key order is fixed, so equal configs have
/// equal ETags. The key names a connector, not a card: on a box with two cards that both have,
/// say, an `HDMI-A-1`, only one of the two can have a screen (a design limit, vstack#67).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    /// The CPU cores the whole service runs on (vstack#51, a box setting: on a cambox never the
    /// capture core or the grabber IRQ's core), applied live to every thread; `None` = every
    /// core the service was started with (its unit's `CPUAffinity`).
    #[serde(default)]
    pub cpus: Option<Vec<u32>>,
    #[serde(default)]
    pub screens: std::collections::BTreeMap<String, ScreenConfig>,
}

impl Default for Config {
    /// One screen on the first connected connector, as a v1 default was.
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            cpus: None,
            screens: [(AUTO.to_string(), ScreenConfig::default())].into(),
        }
    }
}

/// One screen: what one HDMI output shows and plays (a v1 config's whole content).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenConfig {
    /// `false` = the port stays dark: nothing received, the connector not driven.
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub video: VideoSettings,
    #[serde(default)]
    pub audio: AudioSettings,
    #[serde(default)]
    pub output: OutputSettings,
}

impl Default for ScreenConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            video: VideoSettings::default(),
            audio: AudioSettings::default(),
            output: OutputSettings::default(),
        }
    }
}

fn yes() -> bool {
    true
}

/// A version 1 file: one screen, its connector inside `output`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigV1 {
    #[allow(dead_code)]
    version: u32,
    #[serde(default)]
    video: VideoSettings,
    #[serde(default)]
    audio: AudioSettings,
    #[serde(default)]
    output: OutputV1,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputV1 {
    #[serde(default = "auto")]
    card: String,
    #[serde(default = "auto")]
    connector: String,
    #[serde(default = "auto")]
    mode: String,
}

impl Default for OutputV1 {
    fn default() -> Self {
        Self {
            card: auto(),
            connector: auto(),
            mode: auto(),
        }
    }
}

impl From<ConfigV1> for Config {
    fn from(v1: ConfigV1) -> Self {
        let screen = ScreenConfig {
            enabled: true,
            video: v1.video,
            audio: v1.audio,
            output: OutputSettings {
                card: v1.output.card,
                mode: v1.output.mode,
            },
        };
        Self {
            version: CONFIG_VERSION,
            cpus: None,
            screens: [(v1.output.connector, screen)].into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoSettings {
    /// An NDI source's exact name (a pin: never a substring, never another), or `None` = the
    /// fleet default through av-ndi's preview resolver (camera-box #1362/#1431).
    #[serde(default)]
    pub ndi_source: Option<String>,
    /// Which of the source's streams to take (vstack#51).
    #[serde(default)]
    pub bandwidth: VideoBandwidth,
    /// Which library received it, a choice from v1.9.41 to v2.2.0. It is nstack now (vstack#154).
    #[serde(default, rename = "library", skip_serializing)]
    pub retired_library: rig::Retired,
    /// Only this part of the source's picture is shown, over the whole output (vstack#215):
    /// the screens of a wall each take their own from one source. `None` = the whole picture.
    #[serde(default)]
    pub part: Option<Part>,
    /// The screen is part of a wall (vstack#130): the wall's screens change their pictures in
    /// the same refresh, matched by the moment the sender sent them, this long (ms) after the earliest
    /// one could be shown. It is the reserve against uneven arrival. `None` = it plays alone.
    #[serde(default)]
    pub wall_reserve_ms: Option<u32>,
    /// After a loss of the source its last picture stays until the source sends one that is not
    /// black, at the longest this long (s); then the live picture is faded in (vstack#148).
    /// `None` = the first picture that comes is shown at once.
    #[serde(default = "return_wait_s")]
    pub return_wait_s: Option<u32>,
}

/// The owner's, 23.12.2026.
fn return_wait_s() -> Option<u32> {
    Some(20)
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            ndi_source: None,
            bandwidth: VideoBandwidth::default(),
            retired_library: rig::Retired,
            part: None,
            wall_reserve_ms: None,
            return_wait_s: return_wait_s(),
        }
    }
}

/// The width and the height a [`Part`] may have.
pub const PART_SIZE: std::ops::RangeInclusive<u32> = 16..=8192;

/// A part of a picture in the source's own pixels, written `WxH+X+Y`: its size, then its top left
/// corner. The width and X are even, since a 4:2:2 row is made of pixel pairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Part {
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
}

impl Part {
    /// Whether a picture of this size has the whole part.
    pub fn within(&self, width: usize, height: usize) -> bool {
        (self.x + self.width) as usize <= width && (self.y + self.height) as usize <= height
    }
}

impl std::fmt::Display for Part {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}+{}+{}", self.width, self.height, self.x, self.y)
    }
}

impl From<Part> for String {
    fn from(p: Part) -> Self {
        p.to_string()
    }
}

impl std::str::FromStr for Part {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || format!("video.part {s:?}: expected WxH+X+Y (e.g. 860x360+1720+0)");
        // four digits as in the schema; no sign gets here: a `+` separates, u32 refuses a `-`
        let num = |t: Option<&str>| {
            t.filter(|t| t.len() <= 4)
                .and_then(|t| t.parse::<u32>().ok())
                .ok_or_else(bad)
        };
        let mut at = s.split('+');
        let (w, h) = at.next().and_then(|t| t.split_once('x')).ok_or_else(bad)?;
        let part = Self {
            width: num(Some(w))?,
            height: num(Some(h))?,
            x: num(at.next())?,
            y: num(at.next())?,
        };
        if at.next().is_some() {
            return Err(bad());
        }
        let (min, max) = (PART_SIZE.start(), PART_SIZE.end());
        if !PART_SIZE.contains(&part.width)
            || !PART_SIZE.contains(&part.height)
            || part.x > *max
            || part.y > *max
        {
            return Err(format!(
                "video.part {s:?}: width and height {min} to {max}, X and Y up to {max}"
            ));
        }
        if part.width % 2 == 1 || part.x % 2 == 1 {
            return Err(format!("video.part {s:?}: the width and X must be even"));
        }
        Ok(part)
    }
}

impl TryFrom<String> for Part {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        s.parse()
    }
}

/// The wait for a good picture after a loss (s).
pub const RETURN_WAIT_S: std::ops::RangeInclusive<u32> = 1..=60;

/// The reserve a wall may have (ms): under it a picture is not drawn in time; over it a 4K
/// XRGB output's delay line has no room (8 buffers, 133 ms at 60 pictures a second).
pub const WALL_RESERVE_MS: std::ops::RangeInclusive<u32> = 5..=100;

/// Which of an NDI source's streams the picture comes from (vstack#51).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum VideoBandwidth {
    /// The full picture.
    #[default]
    Full,
    /// NDI's low-bandwidth proxy stream (`recv_bandwidth_lowest`): a smaller picture and a
    /// lighter decode, enough for a cameraman's monitor.
    Preview,
}

impl VideoBandwidth {
    /// The config's word for it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Preview => "preview",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AudioSource {
    /// The sound of the NDI connection the picture comes from.
    #[default]
    Ndi,
    /// No sound.
    Off,
}

/// What gives way when the picture is slower than the sound (owner 8.12.2026, vstack#51). A
/// later sound is always met by the picture waiting (bounded): the sound sets the pace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AudioSync {
    /// The sound is never padded: it plays as early as it cleanly can, and an earlier sound
    /// than the picture is only reported (the PP vestibule, where the PA meets the hall's own
    /// sound).
    #[default]
    LowestLatency,
    /// The sound is padded to a slower picture.
    LipSync,
}

/// The retired `audio.dante_channel` key (vstack#76): only `null` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RetiredDanteChannel;

impl<'de> Deserialize<'de> for RetiredDanteChannel {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Option::<serde::de::IgnoredAny>::deserialize(d)? {
            None => Ok(Self),
            Some(_) => Err(serde::de::Error::custom(
                "dante_channel: retired, only null is read (vstack#76: no Dante inside vdisplay, \
                 the sound on media boxes is dstack's dlisten)",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSettings {
    #[serde(default)]
    pub source: AudioSource,
    /// What gives way when the picture is slower than the sound.
    #[serde(default)]
    pub sync: AudioSync,
    /// Retired (vstack#76): no Dante inside vdisplay, the sound on media boxes is dstack's
    /// dlisten (owner 15.12.2026). Files and dcontroller PUTs written before still carry
    /// `"dante_channel": null`, so null is read and never written back; anything else is refused.
    #[serde(default, rename = "dante_channel", skip_serializing)]
    pub retired_dante_channel: RetiredDanteChannel,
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
            sync: AudioSync::default(),
            retired_dante_channel: RetiredDanteChannel,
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

/// A screen's HDMI output; its connector is the screen's key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSettings {
    /// The DRM card: `auto` (the first card with the connector) or a path such as
    /// `/dev/dri/card0`, which is tried first only: the number can change at a restart
    /// (vstack#216). A screen keyed `auto` stays with a named card that is there: a monitor that
    /// is off must not move it to another card.
    #[serde(default = "auto")]
    pub card: String,
    /// `auto` (the connector's preferred mode) or `WxH@Hz`, e.g. `1920x1080@50`.
    #[serde(default = "auto")]
    pub mode: String,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            card: auto(),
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

impl ScreenConfig {
    /// A change from `self` to `new` the sound must be rebuilt for (its device, gain, limiter);
    /// a picture-only change keeps it playing.
    pub fn reconfigures_sound(&self, new: &ScreenConfig) -> bool {
        self.audio != new.audio
    }

    /// A change from `self` to `new` the HDMI output must be reopened for (its buffers have the
    /// size of the part shown).
    pub fn reconfigures_picture(&self, new: &ScreenConfig) -> bool {
        self.output != new.output || self.video.part != new.video.part
    }

    /// Every rule a screen must meet; the message names the field, `at` its screen
    /// (`screens.HDMI-A-1.`).
    pub fn validate(&self, at: &str) -> Result<(), String> {
        if matches!(self.video.ndi_source.as_deref(), Some(s) if blank(s)) {
            return Err(format!(
                "{at}video.ndi_source: empty (use null for the fleet default source)"
            ));
        }
        if let Some(s) = self
            .video
            .return_wait_s
            .filter(|s| !RETURN_WAIT_S.contains(s))
        {
            let (min, max) = (RETURN_WAIT_S.start(), RETURN_WAIT_S.end());
            return Err(format!(
                "{at}video.return_wait_s: {s} s, allowed {min} to {max}"
            ));
        }
        let a = &self.audio;
        if a.source != AudioSource::Off && blank(&a.pcm) {
            return Err(format!("{at}audio.pcm: empty (an ALSA playback device)"));
        }
        if !(LATENCY_MIN_MS..=LATENCY_MAX_MS).contains(&a.latency_ms) {
            return Err(format!(
                "{at}audio.latency_ms {}: outside {LATENCY_MIN_MS}..{LATENCY_MAX_MS}",
                a.latency_ms
            ));
        }
        if !(GAIN_MIN_DB..=GAIN_MAX_DB).contains(&a.gain_db) {
            return Err(format!(
                "{at}audio.gain_db {}: outside {GAIN_MIN_DB}..{GAIN_MAX_DB}",
                a.gain_db
            ));
        }
        if let Some(c) = a.limiter_ceiling_dbfs {
            if !(CEILING_MIN_DBFS..=CEILING_MAX_DBFS).contains(&c) {
                return Err(format!(
                    "{at}audio.limiter_ceiling_dbfs {c}: outside {CEILING_MIN_DBFS}..{CEILING_MAX_DBFS}"
                ));
            }
        }
        let o = &self.output;
        if !is_card(&o.card) {
            // The service opens it read-write as root: only a DRM card node, never any path.
            return Err(format!(
                "{at}output.card {:?}: expected \"auto\" or /dev/dri/cardN",
                o.card
            ));
        }
        parse_output_mode(&o.mode).map_err(|e| format!("{at}output.{e}"))?;
        Ok(())
    }
}

/// Whether a config is of this format.
fn v_is(config: &serde_json::Value, version: u32) -> bool {
    config["version"].as_u64() == Some(version.into())
}

impl Config {
    /// Parse and validate a config file's text: version 2, or a version 1 file (one screen).
    pub fn from_json(s: &str) -> Result<Self, String> {
        Self::from_value(serde_json::from_str(s).map_err(|e| format!("config: {e}"))?)
    }

    /// The same for the service's own file, which a newer version may have saved: what this one does
    /// not know, a key or a choice, is left out, and its paths come with the config (vstack#159). What
    /// else does not fit, such as a number outside the bounds or a mode of a new form, still refuses
    /// the file.
    pub fn from_file(s: &str) -> Result<(Self, Vec<String>), String> {
        let mut v = serde_json::from_str(s).map_err(|e| format!("config: {e}"))?;
        let left_out = if v_is(&v, CONFIG_VERSION_V1) {
            Vec::new()
        } else {
            rig_service::take_unknown(&mut v, &config_schema(&[]))
        };
        match Self::from_value(v) {
            Ok(config) => Ok((config, left_out)),
            Err(e) if left_out.is_empty() => Err(e),
            Err(e) => Err(format!("{e} (left out before: {})", left_out.join(", "))),
        }
    }

    fn from_value(v: serde_json::Value) -> Result<Self, String> {
        let cfg: Self = if v_is(&v, CONFIG_VERSION_V1) {
            serde_json::from_value::<ConfigV1>(v)
                .map_err(|e| format!("config: {e}"))?
                .into()
        } else {
            serde_json::from_value(v).map_err(|e| format!("config: {e}"))?
        };
        cfg.validate()?;
        Ok(cfg)
    }

    /// The config's revision for `ETag` / `If-Match` (dcontroller#197): a 64-bit FNV-1a of its
    /// JSON, quoted. Equal configs give equal tags, and a write against another tag is stale.
    pub fn etag(&self) -> String {
        rig_service::etag(&self.to_json())
    }

    /// Whether a PUT's `If-Match` header lets it replace this config (RFC 9110 13.1.1): `*`
    /// (any config: there always is one), or a list naming this config's tag. A weak tag (`W/`)
    /// never matches: If-Match compares strongly.
    pub fn if_match_allows(&self, header: &str) -> bool {
        rig_service::if_match_allows(header, &self.etag())
    }

    /// The pretty JSON a config file holds.
    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("a config always serializes");
        s.push('\n');
        s
    }

    /// The screens that show something (`enabled`), in key order.
    pub fn enabled(&self) -> impl Iterator<Item = (&String, &ScreenConfig)> {
        self.screens.iter().filter(|(_, s)| s.enabled)
    }

    /// Every rule a config must meet; the message names the field.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != CONFIG_VERSION {
            return Err(format!(
                "version {}: this build reads version {CONFIG_VERSION} (and {CONFIG_VERSION_V1})",
                self.version
            ));
        }
        cpus::validate(self.cpus.as_deref())?;
        if self.screens.len() > MAX_SCREENS {
            return Err(format!(
                "screens: {} screens, at most {MAX_SCREENS}",
                self.screens.len()
            ));
        }
        let mut seen: Vec<String> = Vec::new();
        for (key, screen) in &self.screens {
            if blank(key) {
                return Err(
                    "screens: an empty key (a DRM connector name such as HDMI-A-1, or auto)".into(),
                );
            }
            let folded = key.to_lowercase();
            // the open takes `auto` exactly: another case would be looked up as a connector
            if folded == AUTO && key != AUTO {
                return Err(format!(
                    "screens.{key}: write auto in lower case (or name a DRM connector)"
                ));
            }
            if seen.contains(&folded) {
                return Err(format!(
                    "screens.{key}: a second screen on the same connector"
                ));
            }
            seen.push(folded);
            screen.validate(&format!("screens.{key}."))?;
        }
        self.validate_wall()
    }

    /// The screens of a wall wait equally long, and none waits for its sound besides.
    fn validate_wall(&self) -> Result<(), String> {
        let mut wall: Option<(&String, u32)> = None;
        for (key, screen) in self.enabled() {
            let Some(ms) = screen.video.wall_reserve_ms else {
                continue;
            };
            let field = format!("screens.{key}.video.wall_reserve_ms");
            if !WALL_RESERVE_MS.contains(&ms) {
                let (min, max) = (WALL_RESERVE_MS.start(), WALL_RESERVE_MS.end());
                return Err(format!("{field}: {ms} ms, allowed {min} to {max}"));
            }
            if screen.audio.source != AudioSource::Off {
                return Err(format!(
                    "{field}: a wall's screen plays no sound (set screens.{key}.audio.source to off)"
                ));
            }
            match wall {
                Some((first, other)) if other != ms => {
                    return Err(format!(
                        "{field}: {ms} ms, but {other} ms on {first}: a wall has one reserve"
                    ));
                }
                Some(_) => {}
                None => wall = Some((key, ms)),
            }
        }
        Ok(())
    }
}

/// The totals at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    pub video_received: u64,
    pub video_presented: u64,
    pub video_dropped: u64,
    pub video_unreadable: u64,
    pub audio_frames: u64,
    pub audio_underruns: u64,
    pub audio_overruns: u64,
    pub audio_reopen_drops: u64,
    /// Pauses in the sound that the sender's own stamps show too (vstack#51): the sender paused,
    /// or a frame was lost on the network. One the sender and the way made together counts in both.
    #[serde(default)]
    pub audio_pauses_sender: u64,
    /// Pauses in the sound that arose after the sender's submit: on the way or in vdisplay.
    #[serde(default)]
    pub audio_pauses_way: u64,
    pub av_corrections: u64,
    /// Pictures of a wall this screen showed in another refresh than the wall's first screen.
    #[serde(default)]
    pub wall_apart: u64,
    /// Pictures of a wall that were ready too late for their due time (vstack#130).
    #[serde(default)]
    pub wall_late: u64,
    /// The process's minor page faults since it started (getrusage `ru_minflt`, vstack#51): the
    /// kernel work behind mapping memory, which a cambox's USB capture shares the CPUs with.
    #[serde(default)]
    pub minor_faults: u64,
    /// The process's CPU time since it started (µs, getrusage user + system, every thread: the
    /// NDI library's decode threads too, vstack#51).
    #[serde(default)]
    pub cpu_us: u64,
}

/// Per-second rates between two readings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Rates {
    pub video_received_fps: f64,
    pub video_presented_fps: f64,
    pub video_dropped_ps: f64,
    /// Pictures of a wall shown in another refresh than on its first screen (vstack#130).
    #[serde(default)]
    pub wall_apart_ps: f64,
    /// Pictures of a wall that were ready too late for their due time.
    #[serde(default)]
    pub wall_late_ps: f64,
    pub audio_frames_ps: f64,
    pub audio_underruns_ps: f64,
    /// The process's minor page faults per second (vstack#51).
    #[serde(default)]
    pub minor_faults_ps: f64,
    /// The process's CPU use (%, 100 = one core busy the whole period, vstack#51).
    #[serde(default)]
    pub cpu_pct: f64,
    /// The copy of a frame into the output's back buffer (µs): the median and the 99th
    /// percentile of the frames drawn in the period; `None` when none was drawn, and in the
    /// health window (its rates are totals' differences).
    #[serde(default)]
    pub draw_median_us: Option<f64>,
    #[serde(default)]
    pub draw_p99_us: Option<f64>,
}

impl Rates {
    /// The rates from `before` to `now` over `secs`. A non-positive window gives zeros.
    pub fn between(before: Totals, now: Totals, secs: f64) -> Self {
        if secs <= 0.0 {
            return Self::default();
        }
        let r = |a: u64, b: u64| b.saturating_sub(a) as f64 / secs;
        Self {
            video_received_fps: r(before.video_received, now.video_received),
            video_presented_fps: r(before.video_presented, now.video_presented),
            video_dropped_ps: r(before.video_dropped, now.video_dropped),
            wall_apart_ps: r(before.wall_apart, now.wall_apart),
            wall_late_ps: r(before.wall_late, now.wall_late),
            audio_frames_ps: r(before.audio_frames, now.audio_frames),
            audio_underruns_ps: r(before.audio_underruns, now.audio_underruns),
            minor_faults_ps: r(before.minor_faults, now.minor_faults),
            // µs of CPU per s of wall time = per 1e6; as % of one core
            cpu_pct: r(before.cpu_us, now.cpu_us) / 10_000.0,
            draw_median_us: None,
            draw_p99_us: None,
        }
    }
}

/// What `GET /api/status` and every `/api/ws` message carry: the process, then each screen
/// (vstack#67).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub app: String,
    pub version: String,
    /// This process's run: a new one after every start (a restart reads as a new id).
    pub run_id: String,
    /// The service's verdict on itself ([`judge`]): the worst of the process's own problems and
    /// every screen's; dcontroller never guesses thresholds.
    pub health: Health,
    /// Every problem behind `health`, one operator line each (a screen's begins with its key);
    /// empty when ok.
    pub problems: Vec<String>,
    pub config: Config,
    /// What was wrong with the config file at start: it was refused (the service then runs on the
    /// defaults), or used without what this version does not know.
    pub config_error: Option<String>,
    /// Why the box's text console could not be hidden (its VT put in graphics mode): fbcon text
    /// and its cursor may then show whenever no picture is out. `None` = hidden, or no console.
    #[serde(default)]
    pub console_error: Option<String>,
    /// The process's CPU use over the last period (%, 100 = one core busy, every thread: the NDI
    /// library's decode threads too, vstack#51).
    #[serde(default)]
    pub cpu_pct: f64,
    /// The process's minor page faults per second over the last period (vstack#51).
    #[serde(default)]
    pub minor_faults_ps: f64,
    /// The CPU cores the process runs on now (`sched_getaffinity`, vstack#51): the config's
    /// `cpus` once applied, else the cores it was started with; `None` when unreadable.
    #[serde(default)]
    pub cpus: Option<Vec<u32>>,
    /// Why the config's `cpus` could not be applied (e.g. only offline cores): the service then
    /// stays on the cores it ran on before. `None` = applied.
    #[serde(default)]
    pub cpus_error: Option<String>,
    /// How long the running `GET /api/sources` listing has held its turn (s, from taking it,
    /// a wait for a blocking thread included), `None` when none runs: a large value is a wedged
    /// device call holding every later listing off.
    pub listing_busy_s: Option<f64>,
    /// The rig-service contract version (vstack#75, dcontroller's rig-service-contract.md).
    #[serde(default)]
    pub contract: u32,
    /// The machine the service runs on, from mediabox's identity file (§2); `None` without one.
    #[serde(default)]
    pub machine: Option<rig::Machine>,
    /// Why the identity file could not be read (it exists but is refused); `None` = read or none.
    #[serde(default)]
    pub machine_error: Option<String>,
    /// The service's own on/off (§3): off holds no output, sound device or receiver.
    #[serde(default)]
    pub state: rig::PowerState,
    /// It takes `PUT /api/state` (§3).
    #[serde(default)]
    pub switchable: bool,
    /// Why the saved on/off could not be read or written; `None` = fine.
    #[serde(default)]
    pub state_error: Option<String>,
    /// Each screen of the config, by its key.
    #[serde(default)]
    pub screens: std::collections::BTreeMap<String, ScreenStatus>,
    /// The NDI receivers running: one per distinct source, stream and library, shared by the
    /// screens that show it (vstack#67).
    #[serde(default)]
    pub receivers: Vec<ReceiverStatus>,
}

/// One screen's state (what the one-screen status carried before vstack#67).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenStatus {
    /// The screen's own verdict and problems (also in the process's, prefixed with its key).
    pub health: Health,
    pub problems: Vec<String>,
    /// `false` = the port is dark by config.
    pub enabled: bool,
    /// The output driven: `card connector WxH@Hz`; `None` while none is open.
    #[serde(default)]
    pub output: Option<String>,
    /// What is wrong with the output, in the words of the log (vstack#216): with `output` `None`
    /// why it does not open, else what the operator should set right. `None` = nothing.
    #[serde(default)]
    pub output_problem: Option<String>,
    pub ndi_connected: bool,
    /// The NDI source actually connected (also when `video.ndi_source` is null, the fleet
    /// default); `None` while not connected.
    pub ndi_source_name: Option<String>,
    /// The pixel format the connected receiver asked the library for (`BGRX_BGRA`, vstack#51;
    /// `UYVY_UYVA`, or `UYVY_BGRA` for a source that has to be converted, vstack#170); `None` while
    /// not connected.
    #[serde(default)]
    pub ndi_color: Option<String>,
    /// The size of the last frame the source sent, `WxH` (vstack#51): one other than the
    /// output's mode is drawn scaled. `None` while no frame has arrived from the source.
    #[serde(default)]
    pub ndi_frame: Option<String>,
    /// The stream the connected receiver takes; `None` while not connected.
    #[serde(default)]
    pub ndi_bandwidth: Option<VideoBandwidth>,
    /// The HDMI output's buffer format (`XRGB8888`, `UYVY` or `YUYV`, vstack#51); `None` while
    /// no output is open.
    #[serde(default)]
    pub output_format: Option<String>,
    pub totals: Totals,
    pub rates: Rates,
    /// The sound against the picture as they play now (ms, + = the sound is late): the sound's
    /// delay minus the picture's (its path + the hold).
    pub av_offset_ms: f64,
    /// The sound's own end-to-end delay: an NDI audio frame's arrival to its last sample at the
    /// device's output (the queue + the device's buffer, ms); `None` while no device plays.
    #[serde(default)]
    pub sound_delay_ms: Option<f64>,
    /// How far the sound's rate is moved to the device's clock (ppm, + = the device is the
    /// faster one; vstack#51); 0 while no device plays.
    #[serde(default)]
    pub sound_rate_ppm: f64,
    /// The picture's arrival to its flip (ms), the hold included; `None` until a frame is shown.
    #[serde(default)]
    pub picture_delay_ms: Option<f64>,
    /// How long the picture waits for a later sound (ms, 0 = not at all).
    #[serde(default)]
    pub picture_hold_ms: f64,
    pub limiter_reduction_db: f64,
    /// Why the screen cannot keep step with its wall (vstack#130); `None` = it can, or it
    /// plays alone.
    #[serde(default)]
    pub wall_problem: Option<String>,
    /// The source is back after a loss, and its last picture stays until it sends one that is not
    /// black (vstack#148).
    #[serde(default)]
    pub returning: bool,
    /// What `health` is judged on: the last seconds' rates and the A/V offset that held through
    /// them; `None` until the screen has run that long.
    pub window: Option<HealthWindow>,
}

/// One NDI receiver (vstack#67): the source and stream it takes, and the screens it feeds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiverStatus {
    /// The configured source (`None` = the fleet default).
    pub source: Option<String>,
    pub bandwidth: VideoBandwidth,
    /// Why its library cannot be used, and nothing is received (vstack#154); `None` = nothing wrong
    /// with it.
    #[serde(default)]
    pub library_problem: Option<String>,
    /// The source connected now; `None` while not connected.
    pub connected: Option<String>,
    /// The screens it feeds, by key.
    pub screens: Vec<String>,
}

/// What the box can show and play from (`GET /api/sources`, dcontroller#197: the pickers).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sources {
    /// The NDI sources this box sees now.
    pub ndi: Vec<NdiSource>,
    /// The ALSA playback devices, by the PCM id `audio.pcm` takes.
    pub pcms: Vec<String>,
    /// The DRM cards with their connectors and modes.
    pub cards: Vec<CardInfo>,
    /// A list that could not be read, and why (e.g. no NDI runtime).
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NdiSource {
    pub name: String,
    /// The finder's `ip:port`, when it reports one.
    pub address: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CardInfo {
    /// What `output.card` takes, e.g. `/dev/dri/card0`.
    pub path: String,
    pub connectors: Vec<ConnectorInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectorInfo {
    /// What `output.connector` takes, e.g. `HDMI-A-1`.
    pub name: String,
    pub connected: bool,
    /// What `output.mode` takes: the progressive modes the sink lists (`WxH@Hz`).
    pub modes: Vec<String>,
}

/// A mode as `output.mode` takes it: `1920x1080@50` (progressive: vdisplay never sets an
/// interlaced mode, so none is listed).
pub fn mode_text(width: u32, height: u32, refresh_hz: u32) -> String {
    format!("{width}x{height}@{refresh_hz}")
}

/// A connector's modes as the picker lists them, from `(width, height, refresh_hz, interlaced)`:
/// the progressive ones `output.mode` takes, in the sink's order.
pub fn listed_modes(modes: impl IntoIterator<Item = (u32, u32, u32, bool)>) -> Vec<String> {
    modes
        .into_iter()
        .filter(|m| !m.3)
        .filter_map(|(w, h, hz, _)| listed_mode(w, h, hz))
        .collect()
}

/// Split a listing's items into what was read and, for each that failed, `"<label>: <error>"`.
pub fn split_read<T, E: std::fmt::Display>(
    items: impl IntoIterator<Item = Result<T, E>>,
    label: &str,
) -> (Vec<T>, Vec<String>) {
    let mut ok = Vec::new();
    let mut errors = Vec::new();
    for item in items {
        match item {
            Ok(v) => ok.push(v),
            Err(e) => errors.push(format!("{label}: {e}")),
        }
    }
    (ok, errors)
}

/// A sink's mode as the picker lists it, or `None` when `output.mode` would refuse it (outside
/// the mode bounds): a listed mode is always one a PUT takes.
pub fn listed_mode(width: u32, height: u32, refresh_hz: u32) -> Option<String> {
    let text = mode_text(width, height, refresh_hz);
    matches!(parse_output_mode(&text), Ok(Some(_))).then_some(text)
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
