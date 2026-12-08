//! vdisplay's config and status (vstack#51), shared by the service and its WASM UI: plain serde,
//! no I/O. The one declared config says what to show, what to play, where: JSON, the shape
//! camera-box #1574 designed for its display service (version, video, audio, output), with the
//! fbdev device replaced by a KMS card. Read at start, replaced live over `PUT /api/config`.

pub mod form;
pub mod health;
pub mod schema;

pub use health::{judge, Health, HealthWindow, WindowRing, HEALTH_WINDOW_PERIODS, LISTING_WAIT_S};
pub use schema::config_schema;

use serde::{Deserialize, Serialize};

/// A text with nothing but spaces: Unicode White_Space and U+FEFF, exactly the characters the
/// schema's `[^\s\u0085]` pattern (ECMA `\s` and NEL) counts as space, so the form and the
/// service refuse the same names.
pub fn blank(s: &str) -> bool {
    s.chars().all(|c| c.is_whitespace() || c == '\u{feff}')
}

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
    /// Which of the source's streams to take (vstack#51).
    #[serde(default)]
    pub bandwidth: VideoBandwidth,
}

/// Which of an NDI source's streams the picture comes from (vstack#51).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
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
    /// A Dante channel through dstack's dlisten: declared (camera-box #1574's schema), refused
    /// until it is built (a later step of vstack#51) instead of playing silence.
    Dante,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioSettings {
    #[serde(default)]
    pub source: AudioSource,
    /// What gives way when the picture is slower than the sound.
    #[serde(default)]
    pub sync: AudioSync,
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
            sync: AudioSync::default(),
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

    /// Parse and validate a config file's text.
    pub fn from_json(s: &str) -> Result<Self, String> {
        let cfg: Self = serde_json::from_str(s).map_err(|e| format!("config: {e}"))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// The config's revision for `ETag` / `If-Match` (dcontroller#197): a 64-bit FNV-1a of its
    /// JSON, quoted. Equal configs give equal tags, and a write against another tag is stale.
    pub fn etag(&self) -> String {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.to_json().bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("\"{h:016x}\"")
    }

    /// Whether a PUT's `If-Match` header lets it replace this config (RFC 9110 13.1.1): `*`
    /// (any config: there always is one), or a list naming this config's tag. A weak tag (`W/`)
    /// never matches: If-Match compares strongly.
    pub fn if_match_allows(&self, header: &str) -> bool {
        let header = header.trim();
        if header == "*" {
            return true;
        }
        let now = self.etag();
        header.split(',').map(str::trim).any(|t| t == now)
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
        if matches!(self.video.ndi_source.as_deref(), Some(s) if blank(s)) {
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
        if a.source != AudioSource::Off && blank(&a.pcm) {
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
        if blank(&o.connector) {
            return Err("output.connector: empty (use \"auto\" or a DRM connector name)".into());
        }
        parse_output_mode(&o.mode).map_err(|e| format!("output.{e}"))?;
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
    pub av_corrections: u64,
    /// The process's minor page faults since it started (getrusage `ru_minflt`, vstack#51): the
    /// kernel work behind mapping memory, which a cambox's USB capture shares the CPUs with.
    #[serde(default)]
    pub minor_faults: u64,
    /// The process's CPU time since it started (µs, getrusage user + system, every thread: the
    /// NDI SDK's decode threads too, vstack#51).
    #[serde(default)]
    pub cpu_us: u64,
}

/// Per-second rates between two readings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Rates {
    pub video_received_fps: f64,
    pub video_presented_fps: f64,
    pub video_dropped_ps: f64,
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

/// What `GET /api/status` and every `/api/ws` message carry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub app: String,
    pub version: String,
    /// This process's run: a new one after every start (a restart reads as a new id).
    pub run_id: String,
    /// The service's verdict on itself ([`judge`]); dcontroller never guesses thresholds.
    pub health: Health,
    /// Every problem behind `health`, one operator line each; empty when ok.
    pub problems: Vec<String>,
    pub config: Config,
    /// Why the config file was refused at start (the service then runs on the defaults).
    pub config_error: Option<String>,
    /// Why the box's text console could not be hidden (its VT put in graphics mode): fbcon text
    /// and its cursor may then show whenever no picture is out. `None` = hidden, or no console.
    #[serde(default)]
    pub console_error: Option<String>,
    pub ndi_connected: bool,
    /// The NDI source actually connected (also when `video.ndi_source` is null, the fleet
    /// default); `None` while not connected.
    pub ndi_source_name: Option<String>,
    /// The pixel format the connected receiver asked the SDK for (`BGRX_BGRA` or `UYVY_BGRA`,
    /// vstack#51); `None` while not connected.
    #[serde(default)]
    pub ndi_color: Option<String>,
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
    /// The picture's arrival to its flip (ms), the hold included; `None` until a frame is shown.
    #[serde(default)]
    pub picture_delay_ms: Option<f64>,
    /// How long the picture waits for a later sound (ms, 0 = not at all).
    #[serde(default)]
    pub picture_hold_ms: f64,
    pub limiter_reduction_db: f64,
    /// How long the running `GET /api/sources` listing has held its turn (s, from taking it,
    /// a wait for a blocking thread included), `None` when none runs: a large value is a wedged
    /// device call holding every later listing off.
    pub listing_busy_s: Option<f64>,
    /// What `health` is judged on: the last seconds' rates and the A/V offset that held through
    /// them; `None` until the service has run that long.
    pub window: Option<HealthWindow>,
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
