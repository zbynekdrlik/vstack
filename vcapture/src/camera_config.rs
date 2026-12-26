//! vstack#126 -- the settings of this camera that dcontroller sets over the rig-service contract
//! (`GET`/`PUT /api/config`, `GET /api/schema`, docs/rig-service-contract.md §1): where the JPEG XS
//! picture goes, its resends and its bits per pixel, whether it sends NDI at all (vstack#173), and what
//! the operator's monitor shows after a start (vstack#179).
//! Pure: the file and the running link are [`crate::config_api`]'s.

use crate::preview_tap::PreviewSource;
use camera_box_jxs::jxs_link::assembler::MAX_HOLD_MS;
use rig_service::Retired;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The only config format so far.
pub const CONFIG_VERSION: u32 = 1;
/// The highest bits per pixel the JPEG XS link carries (`jxs_send::MAX_BPP`, Linux only there).
pub const BPP_MAX: u32 = 12;
#[cfg(target_os = "linux")]
const _: () = assert!(BPP_MAX == crate::jxs_send::MAX_BPP);
/// The longest host name DNS carries.
pub const HOST_MAX: usize = 253;
/// The longest rig name of a machine.
pub const NAME_MAX: usize = 63;

/// The whole config. An unknown key is refused, and all but `ndi` and `monitor` are required: a PUT
/// replaces it all, so a forgotten key must never pass for a wanted default. Those two came later
/// (v1.9.43, v2.4.0), and a config without them is from before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraConfig {
    pub version: u32,
    pub jxs: JxsTarget,
    #[serde(default)]
    pub ndi: NdiSettings,
    #[serde(default)]
    pub monitor: MonitorSettings,
}

/// The operator's monitor at the camera's HDMI output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MonitorSettings {
    /// What it shows after a start of the program and when the camera is switched on (vstack#179).
    pub start: PreviewSource,
}

/// The camera's NDI. It has one library, nstack (vstack#154). Not the NDI SDK: its sender throws in a
/// thread of its own when a receiver goes while the greeting still runs, and that ends the whole program,
/// JPEG XS too (vstack#101).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NdiSettings {
    /// Whether the camera sends its picture over NDI (vstack#173).
    pub output: bool,
    /// The library that sent the camera's picture, a choice from v1.9.43 to v2.2.0.
    #[serde(rename = "library", skip_serializing)]
    pub retired_library: Retired,
    /// The one that received the picture for the operator's monitor, from v1.9.45 on.
    #[serde(rename = "monitor_library", skip_serializing)]
    pub retired_monitor_library: Retired,
}

impl Default for NdiSettings {
    fn default() -> Self {
        Self {
            output: true,
            retired_library: Retired,
            retired_monitor_library: Retired,
        }
    }
}

/// The JPEG XS link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JxsTarget {
    /// The receiver's host name or IPv4 address, empty = the link is off.
    pub host: String,
    pub port: u16,
    /// The receiving machine's rig name (the status link's `to`), empty = not known.
    pub name: String,
    /// The reserve the receiver holds, so what it misses can be sent again; 0 = no resends.
    pub resend_hold_ms: u32,
    /// The most bits per pixel the sender may use (with a fixed quality: that quality).
    pub bpp_max: u32,
}

impl JxsTarget {
    /// `host:port`, `None` = the link is off.
    pub fn target(&self) -> Option<String> {
        (!self.host.is_empty()).then(|| format!("{}:{}", self.host, self.port))
    }

    /// The receiving machine's rig name, when it is known.
    pub fn machine(&self) -> Option<String> {
        (!self.name.is_empty()).then(|| self.name.clone())
    }

    /// Whether both run the same link: the machine's name is only shown, never sent.
    pub fn same_link(&self, other: &Self) -> bool {
        (self.target(), self.resend_hold_ms, self.bpp_max)
            == (other.target(), other.resend_hold_ms, other.bpp_max)
    }
}

/// A name of letters, digits, `-`, `_` and `.` (what a host or a rig name is made of).
fn is_name(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

impl CameraConfig {
    /// A PUT's body; the error names the field.
    pub fn from_json(text: &str) -> Result<Self, String> {
        // not by way of a `Value`, which takes a key that is there twice
        Self::checked(serde_json::from_str(text))
    }

    /// The saved file, which a newer version may have written: what this one does not know is left
    /// out, and its paths come with the config (vstack#159).
    pub fn from_file(text: &str) -> Result<(Self, Vec<String>), String> {
        let mut v = serde_json::from_str(text).map_err(|e| format!("config: {e}"))?;
        let left_out = rig_service::take_unknown(&mut v, &schema());
        Ok((Self::checked(serde_json::from_value(v))?, left_out))
    }

    fn checked(read: serde_json::Result<Self>) -> Result<Self, String> {
        let c = read.map_err(|e| format!("config: {e}"))?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<(), String> {
        let j = &self.jxs;
        if self.version != CONFIG_VERSION {
            return Err(format!(
                "version {}: this build reads version {CONFIG_VERSION}",
                self.version
            ));
        }
        if j.host.len() > HOST_MAX || !is_name(&j.host) {
            return Err(format!(
                "jxs.host {:?}: a host name or an IPv4 address, empty = the link is off",
                j.host
            ));
        }
        if j.port == 0 {
            return Err("jxs.port 0: 1..=65535".to_string());
        }
        if j.name.len() > NAME_MAX || !is_name(&j.name) {
            return Err(format!(
                "jxs.name {:?}: the receiving machine's rig name, at most {NAME_MAX} characters",
                j.name
            ));
        }
        if j.resend_hold_ms > MAX_HOLD_MS {
            return Err(format!(
                "jxs.resend_hold_ms {}: 0..={MAX_HOLD_MS}",
                j.resend_hold_ms
            ));
        }
        if !(1..=BPP_MAX).contains(&j.bpp_max) {
            return Err(format!("jxs.bpp_max {}: 1..={BPP_MAX}", j.bpp_max));
        }
        Ok(())
    }

    /// The JSON the API answers.
    pub fn to_json(&self) -> String {
        let mut s = serde_json::to_string_pretty(self).expect("a config always serializes");
        s.push('\n');
        s
    }

    /// The JSON the file holds: without `ndi` or `monitor` while it says nothing but the default. A
    /// version before 1.9.43 refuses a file with a key it does not know, and the camera would lose its
    /// JPEG XS target on a step back.
    /// One before 2.0.4 sends and receives with the NDI SDK then, and one before 2.1.0 sends NDI in any
    /// case.
    pub fn to_file(&self) -> String {
        let mut v = serde_json::to_value(self).expect("a config always serializes");
        if self.ndi == NdiSettings::default() {
            v.as_object_mut().map(|c| c.remove("ndi"));
        }
        if self.monitor == MonitorSettings::default() {
            v.as_object_mut().map(|c| c.remove("monitor"));
        }
        format!("{v:#}\n")
    }

    pub fn etag(&self) -> String {
        rig_service::etag(&self.to_json())
    }

    /// The config a box starts with: its environment (`target` = `CAMERA_BOX_JXS_TARGET`, already
    /// parsed). A box without a target, or with one this config cannot hold, starts with the link
    /// off, the reason beside it; `camera` is its number (a camera's link goes to port 7000 + it).
    pub fn from_box(
        target: Result<Option<String>, String>,
        name: Option<&str>,
        resend_hold_ms: u32,
        bpp_max: u32,
        camera: u8,
    ) -> (Self, Option<String>) {
        let off = Self {
            version: CONFIG_VERSION,
            jxs: JxsTarget {
                host: String::new(),
                port: 7000 + u16::from(camera),
                name: String::new(),
                resend_hold_ms,
                bpp_max,
            },
            ndi: NdiSettings::default(),
            monitor: MonitorSettings::default(),
        };
        let target = match target {
            Ok(None) => return (off, None),
            Ok(Some(t)) => t,
            Err(e) => return (off, Some(e)),
        };
        let mut on = off.clone();
        let (host, port) = target.rsplit_once(':').unwrap_or((&target, ""));
        on.jxs.host = host.to_string();
        on.jxs.port = port.parse().unwrap_or(0);
        if let Err(e) = on.validate() {
            return (off, Some(e));
        }
        // the name is only shown: a wrong one never costs the picture
        let mut named = on.clone();
        named.jxs.name = name.unwrap_or("").trim().to_string();
        match named.validate() {
            Ok(()) => (named, None),
            Err(e) => (on, Some(e)),
        }
    }
}

/// The config's JSON Schema (draft 2020-12), dcontroller's form; the bounds are `validate`'s.
pub fn schema() -> Value {
    let retired = json!({
        "description": "Retired (vstack#154): a camera has one library for NDI, nstack. Read for files and clients from before v2.3.0, whatever it says; never used or written back.",
        "readOnly": true,
        "deprecated": true
    });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Camera config",
        "description": "What this camera sends over JPEG XS and where, whether it sends NDI, and what the operator's monitor shows after a start (vstack#126).",
        "type": "object",
        "additionalProperties": false,
        "required": ["version", "jxs"],
        "properties": {
            "version": {
                "title": "Config format",
                "type": "integer",
                "const": CONFIG_VERSION
            },
            "jxs": {
                "title": "JPEG XS link",
                "type": "object",
                "additionalProperties": false,
                "required": ["host", "port", "name", "resend_hold_ms", "bpp_max"],
                "properties": {
                    "host": {
                        "title": "Receiver",
                        "description": "The receiver's host name or IPv4 address; empty = the link is off. A change restarts only this link, never NDI.",
                        "type": "string",
                        "pattern": "^[A-Za-z0-9._-]*$",
                        "maxLength": HOST_MAX
                    },
                    "port": {
                        "title": "Port",
                        "description": "The UDP port the receiver listens on for this camera.",
                        "type": "integer",
                        "minimum": 1,
                        "maximum": u16::MAX
                    },
                    "name": {
                        "title": "Receiving machine",
                        "description": "The receiver's rig name, e.g. strih-snv: the status link's `to`. Change it together with the receiver.",
                        "type": "string",
                        "pattern": "^[A-Za-z0-9._-]*$",
                        "maxLength": NAME_MAX
                    },
                    "resend_hold_ms": {
                        "title": "Resend reserve",
                        "description": "The reserve the receiver holds for this camera, so what it misses is sent again; 0 = no resends. Must be the receiver's own value.",
                        "type": "integer",
                        "unit": "ms",
                        "minimum": 0,
                        "maximum": MAX_HOLD_MS
                    },
                    "bpp_max": {
                        "title": "Most bits per pixel",
                        "description": "The ceiling of the automatic quality; on a camera whose drop-in fixes the quality, that quality.",
                        "type": "integer",
                        "unit": "bpp",
                        "minimum": 1,
                        "maximum": BPP_MAX
                    }
                }
            },
            "ndi": {
                "title": "NDI",
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "output": {
                        "title": "NDI output",
                        "description": "Off = this camera is no NDI source: its name goes from the network, and it does no work for NDI. Its picture then goes only where JPEG XS sends it, and whoever received it over NDI has none. JPEG XS and the operator's monitor run on. On again takes about a second. Set it on before a step back to a version older than 1.9.43: it cannot read the settings otherwise.",
                        "type": "boolean",
                        "default": true
                    },
                    "library": retired,
                    "monitor_library": retired
                }
            },
            "monitor": {
                "title": "Operator's monitor",
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "start": {
                        "title": "Picture after a start",
                        "description": "What the monitor at the camera shows after a start and when the camera is switched on. interkom = the strih's interkom picture; camera = the camera's own picture; camera_info = layout 3, the camera's picture with autofocus beside it over Ableset, Camera info, PVW and PGM. A change shows at once. A double press of the camera's power button still moves on through the three.",
                        "type": "string",
                        "enum": [
                            PreviewSource::Strih.mode(),
                            PreviewSource::Local.mode(),
                            PreviewSource::CameraAndInfo.mode()
                        ],
                        "default": PreviewSource::default().mode()
                    }
                }
            }
        }
    })
}
