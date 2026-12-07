//! `GET /api/schema` (airuleset#1448's rig service contract): the config as JSON Schema, with
//! the titles, units, bounds and choices dcontroller draws its form from. A field with
//! `x-options: "<key>"` takes its picker from `GET /api/sources[<key>]`; `x-option-value` names
//! the item field the config takes when the list's items are objects.

use crate::*;
use serde_json::{json, Value};

/// The config's JSON Schema (draft 2020-12). The bounds are this crate's constants and the
/// defaults `Config::default()`'s, so the schema never drifts from what `validate` takes.
pub fn config_schema() -> Value {
    let d = Config::default();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "vdisplay config",
        "description": "One NDI source's picture on a local HDMI output and its sound on an ALSA device (vstack#51).",
        "type": "object",
        "additionalProperties": false,
        "required": ["version"],
        "properties": {
            "version": {
                "title": "Config format",
                "type": "integer",
                "const": CONFIG_VERSION,
                "default": d.version
            },
            "video": {
                "title": "Picture",
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "ndi_source": {
                        "title": "NDI source",
                        "description": "An NDI source's exact name; null = the fleet default source.",
                        "type": ["string", "null"],
                        "minLength": 1,
                        "default": d.video.ndi_source,
                        "x-options": "ndi",
                        "x-option-value": "name"
                    }
                }
            },
            "audio": {
                "title": "Sound",
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "source": {
                        "title": "Sound source",
                        "description": "ndi = the sound of the NDI source shown; off = no sound. dante is not built yet.",
                        "type": "string",
                        "enum": ["ndi", "off"],
                        "default": d.audio.source
                    },
                    "dante_channel": {
                        "title": "Dante channel",
                        "description": "<device>:<channel>, for the Dante source (not built yet).",
                        "type": ["string", "null"],
                        "default": d.audio.dante_channel
                    },
                    "pcm": {
                        "title": "Sound device",
                        "description": "The ALSA playback device by its PCM id; a missing one plays nothing, never another.",
                        "type": "string",
                        "minLength": 1,
                        "default": d.audio.pcm,
                        "x-options": "pcms"
                    },
                    "latency_ms": {
                        "title": "Device buffer",
                        "type": "integer",
                        "unit": "ms",
                        "minimum": LATENCY_MIN_MS,
                        "maximum": LATENCY_MAX_MS,
                        "default": d.audio.latency_ms
                    },
                    "gain_db": {
                        "title": "Gain",
                        "type": "number",
                        "unit": "dB",
                        "minimum": GAIN_MIN_DB,
                        "maximum": GAIN_MAX_DB,
                        "default": d.audio.gain_db
                    },
                    "limiter_ceiling_dbfs": {
                        "title": "Limiter ceiling",
                        "description": "null = no limiter.",
                        "type": ["number", "null"],
                        "unit": "dBFS",
                        "minimum": CEILING_MIN_DBFS,
                        "maximum": CEILING_MAX_DBFS,
                        "default": d.audio.limiter_ceiling_dbfs
                    }
                }
            },
            "output": {
                "title": "HDMI output",
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "card": {
                        "title": "Graphics card",
                        "description": "auto = the first card with a connected output, or a path such as /dev/dri/card0.",
                        "type": "string",
                        "default": d.output.card,
                        "x-options": "cards",
                        "x-option-value": "path"
                    },
                    "connector": {
                        "title": "Output",
                        "description": "auto = the first connected one, or a name such as HDMI-A-1 (the card's connectors in /api/sources).",
                        "type": "string",
                        "default": d.output.connector
                    },
                    "mode": {
                        "title": "Mode",
                        "description": "auto = the sink's preferred mode, or WxH@Hz such as 1920x1080@50 (the connector's modes in /api/sources).",
                        "type": "string",
                        "pattern": "^(auto|[0-9]+x[0-9]+@[0-9]+)$",
                        "default": d.output.mode
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every key of `v` (an object) with its sub-keys, as dotted paths.
    fn paths(v: &Value, at: &str, out: &mut Vec<String>) {
        if let Value::Object(m) = v {
            for (k, x) in m {
                let p = if at.is_empty() {
                    k.clone()
                } else {
                    format!("{at}.{k}")
                };
                out.push(p.clone());
                paths(x, &p, out);
            }
        }
    }

    /// The schema's property paths, the same way.
    fn schema_paths(v: &Value, at: &str, out: &mut Vec<String>) {
        if let Some(Value::Object(m)) = v.get("properties") {
            for (k, x) in m {
                let p = if at.is_empty() {
                    k.clone()
                } else {
                    format!("{at}.{k}")
                };
                out.push(p.clone());
                schema_paths(x, &p, out);
            }
        }
    }

    fn field<'a>(s: &'a Value, path: &str) -> &'a Value {
        path.split('.').fold(s, |v, k| &v["properties"][k])
    }

    #[test]
    fn the_schema_names_every_config_field_and_no_other() {
        let mut want = vec![];
        paths(
            &serde_json::to_value(Config::default()).unwrap(),
            "",
            &mut want,
        );
        let mut got = vec![];
        schema_paths(&config_schema(), "", &mut got);
        want.sort();
        got.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn every_default_is_the_configs_default() {
        let s = config_schema();
        let mut leaves = vec![];
        schema_paths(&s, "", &mut leaves);
        let d = serde_json::to_value(Config::default()).unwrap();
        for p in leaves {
            let f = field(&s, &p);
            if f.get("properties").is_some() {
                continue;
            }
            let want = p.split('.').fold(&d, |v, k| &v[k]);
            assert_eq!(&f["default"], want, "{p}");
        }
    }

    #[test]
    fn bounds_are_what_validate_takes() {
        let s = config_schema();
        let b = |p: &str| {
            (
                field(&s, p)["minimum"].as_f64().unwrap(),
                field(&s, p)["maximum"].as_f64().unwrap(),
            )
        };
        assert_eq!(
            b("audio.latency_ms"),
            (LATENCY_MIN_MS as f64, LATENCY_MAX_MS as f64)
        );
        assert_eq!(b("audio.gain_db"), (GAIN_MIN_DB as f64, GAIN_MAX_DB as f64));
        assert_eq!(
            b("audio.limiter_ceiling_dbfs"),
            (CEILING_MIN_DBFS as f64, CEILING_MAX_DBFS as f64)
        );
        let mut c = Config::default();
        c.audio.latency_ms = LATENCY_MAX_MS;
        c.audio.gain_db = GAIN_MIN_DB;
        c.audio.limiter_ceiling_dbfs = Some(CEILING_MIN_DBFS);
        assert_eq!(c.validate(), Ok(()));
        c.audio.latency_ms = LATENCY_MAX_MS + 1;
        assert!(c.validate().is_err());
        assert_eq!(field(&s, "version")["const"], CONFIG_VERSION);
    }

    #[test]
    fn every_sound_source_listed_is_accepted_and_dante_is_not_listed() {
        let s = config_schema();
        let listed = field(&s, "audio.source")["enum"]
            .as_array()
            .unwrap()
            .clone();
        assert!(!listed.contains(&Value::from("dante")));
        for v in listed {
            let mut c = serde_json::to_value(Config::default()).unwrap();
            c["audio"]["source"] = v.clone();
            let c: Config = serde_json::from_value(c).unwrap();
            assert_eq!(c.validate(), Ok(()), "{v}");
        }
    }

    #[test]
    fn pickers_name_lists_the_sources_carry() {
        let s = config_schema();
        let src = serde_json::to_value(Sources::default()).unwrap();
        let mut found = vec![];
        for p in ["video.ndi_source", "audio.pcm", "output.card"] {
            let key = field(&s, p)["x-options"].as_str().unwrap();
            assert!(src.get(key).is_some(), "{p} -> {key}");
            found.push(key);
        }
        assert_eq!(found, ["ndi", "pcms", "cards"]);
        let ndi = NdiSource {
            name: "A".into(),
            address: None,
        };
        let card = CardInfo {
            path: "/dev/dri/card0".into(),
            connectors: vec![],
        };
        let item = |v: &Value, p: &str| v[field(&s, p)["x-option-value"].as_str().unwrap()].clone();
        assert_eq!(
            item(&serde_json::to_value(ndi).unwrap(), "video.ndi_source"),
            "A"
        );
        assert_eq!(
            item(&serde_json::to_value(card).unwrap(), "output.card"),
            "/dev/dri/card0"
        );
    }

    #[test]
    fn the_mode_pattern_matches_what_validate_takes() {
        let s = config_schema();
        assert_eq!(
            field(&s, "output.mode")["pattern"],
            "^(auto|[0-9]+x[0-9]+@[0-9]+)$"
        );
        let mut c = Config::default();
        c.output.mode = "1920x1080@50".into();
        assert_eq!(c.validate(), Ok(()));
    }
}
