//! `GET /api/schema` (airuleset#1448's rig service contract): the config as JSON Schema, with
//! the titles, units, bounds and choices dcontroller draws its form from. A field with
//! `x-options: "<key>"` takes its picker from `GET /api/sources[<key>]`; `x-option-value` names
//! the item field the config takes when the list's items are objects.

use crate::*;
use serde_json::{json, Value};

/// The config's JSON Schema (draft 2020-12). The bounds are this crate's constants and the
/// defaults `Config::default()`'s, so the schema never drifts from what `validate` takes.
/// `connectors` are the box's own DRM connectors (vstack#67): each is listed as a screen, so
/// dcontroller shows a row per port; any other key (`auto`, a connector not plugged now) takes
/// the same item.
pub fn config_schema(connectors: &[String]) -> Value {
    let d = Config::default();
    let item = screen_schema();
    let listed: serde_json::Map<String, Value> = connectors
        .iter()
        .map(|c| (c.clone(), item.clone()))
        .collect();
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "vdisplay config",
        "description": "Each HDMI output's NDI picture and its sound on an ALSA device (vstack#51, vstack#67).",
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
            "cpus": {
                "title": "CPU cores",
                "description": format!("The core numbers the whole service runs on (every thread, the NDI decode included), applied live; null = every core the service was started with (its unit's CPUAffinity). On a camera box never the capture core or the core of the grabber's USB interrupt. Cores 0..{}.", crate::cpus::CPUS_MAX - 1),
                "type": ["array", "null"],
                "items": {"type": "integer", "minimum": 0, "maximum": crate::cpus::CPUS_MAX - 1},
                "minItems": 1,
                "uniqueItems": true,
                "default": d.cpus
            },
            "screens": {
                "title": "Screens",
                "description": format!("One per HDMI output, keyed by its connector (e.g. HDMI-A-1) or auto = the first connected one no other screen drives; at most {MAX_SCREENS}. A connector name is one screen on the whole box: two cards with the same connector name cannot both have one."),
                "type": "object",
                "maxProperties": MAX_SCREENS,
                // a key is never blank (validate's blank(), as the source name's pattern)
                "propertyNames": {"pattern": "[^\\s\\u0085]"},
                "properties": listed,
                "additionalProperties": item,
                "default": d.screens
            }
        }
    })
}

/// Takes out of `config` what this schema does not have, a property or one of the choices of one, and
/// gives the paths of it (vstack#159: a file that a newer version saved).
pub(crate) fn take_unknown(config: &mut Value) -> Vec<String> {
    fn walk(value: &mut Value, schema: &Value, path: &str, out: &mut Vec<String>) {
        let (Value::Object(object), Some(known)) = (value, schema["properties"].as_object()) else {
            return;
        };
        // a map's items, whatever their keys are
        let other = schema.get("additionalProperties").filter(|s| s.is_object());
        object.retain(|key, value| {
            let path = format!("{path}{key}");
            let Some(schema) = known.get(key).or(other) else {
                out.push(path);
                return false;
            };
            if schema["enum"]
                .as_array()
                .is_some_and(|e| !e.contains(value))
            {
                out.push(format!("{path} ({value})"));
                return false;
            }
            walk(value, schema, &format!("{path}."), out);
            true
        });
    }
    let mut out = Vec::new();
    walk(config, &config_schema(&[]), "", &mut out);
    out
}

/// One screen's schema: what one HDMI output shows and plays.
pub fn screen_schema() -> Value {
    let d = ScreenConfig::default();
    json!({
        "title": "Screen",
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "enabled": {
                "title": "On",
                "description": "Off = the port stays dark (no NDI receiver, the connector not driven).",
                "type": "boolean",
                "default": d.enabled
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
                        "pattern": "[^\\s\\u0085]",
                        "default": d.video.ndi_source,
                        "x-options": "ndi",
                        "x-option-value": "name"
                    },
                    "bandwidth": {
                        "title": "NDI stream",
                        "description": "full = the full picture; preview = the source's low-bandwidth proxy stream (a smaller picture, a lighter decode, e.g. for a cameraman's monitor). A change reconnects the input.",
                        "type": "string",
                        "enum": ["full", "preview"],
                        "default": d.video.bandwidth
                    },
                    "library": {
                        "title": "NDI library",
                        "description": "sdk = NDI's own library; nstack = ours, which writes every lost picture, pause and reconnect into the log with its reason. The box needs the library's file: without it the input does not connect, and the log says so. nstack finds sources by mDNS only: not for a box with an NDI discovery server or a Dante network. A change reconnects the input.",
                        "type": "string",
                        "enum": ["sdk", "nstack"],
                        "default": d.video.library
                    },
                    "wall_reserve_ms": {
                        "title": "Wall reserve",
                        "description": "The outputs of one wall change their pictures in the same refresh: set the same reserve on each of its screens, and their sound to off. It is how long a picture waits after the earliest moment it could be shown, against uneven arrival: more = fewer lost pictures, a later wall. The sources must come from one sender (the pictures are matched by the moment it sent them). null = the screen plays alone.",
                        "type": ["integer", "null"],
                        "unit": "ms",
                        "minimum": WALL_RESERVE_MS.start(),
                        "maximum": WALL_RESERVE_MS.end(),
                        "default": d.video.wall_reserve_ms
                    },
                    "return_wait_s": {
                        "title": "Wait after a loss",
                        "description": "When the source is lost, its last picture stays on the screen. When it is back, the screen waits for a picture that is not black, at the longest this long, and fades it in. The sound returns at once. null = the first picture is shown as it comes.",
                        "type": ["integer", "null"],
                        "unit": "s",
                        "minimum": RETURN_WAIT_S.start(),
                        "maximum": RETURN_WAIT_S.end(),
                        "default": d.video.return_wait_s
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
                        "description": "ndi = the sound of the NDI source shown; off = no sound.",
                        "type": "string",
                        "enum": ["ndi", "off"],
                        "default": d.audio.source
                    },
                    "dante_channel": {
                        "description": "Retired (vstack#76): no Dante inside vdisplay. Read only as null, for files and clients from before v0.1.46; never written back.",
                        "type": "null",
                        "default": null,
                        "readOnly": true,
                        "deprecated": true
                    },
                    "sync": {
                        "title": "Sound and picture",
                        "description": "When the picture is slower than the sound: lowest_latency = the sound is never padded (as early as it plays cleanly; the offset is only reported); lip_sync = the sound is padded to the picture. A later sound is always met by the picture waiting (up to 300 ms).",
                        "type": "string",
                        "enum": ["lowest_latency", "lip_sync"],
                        "default": d.audio.sync
                    },
                    "pcm": {
                        "title": "Sound device",
                        "description": "The ALSA playback device by its PCM id; a missing one plays nothing, never another. Required unless the sound is off.",
                        "type": "string",
                        "default": d.audio.pcm,
                        "x-options": "pcms"
                    },
                    "latency_ms": {
                        "title": "Device buffer",
                        "description": "Whole milliseconds.",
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
                        "pattern": "^(auto|/dev/dri/card[0-9]+)$",
                        "default": d.output.card,
                        "x-options": "cards",
                        "x-option-value": "path"
                    },
                    "mode": {
                        "title": "Mode",
                        "description": format!(
                            "auto = the sink's preferred mode, or WxH@Hz such as 1920x1080@50 (the connector's modes in /api/sources); W {MODE_MIN_WIDTH}..{MODE_MAX_WIDTH}, H {MODE_MIN_HEIGHT}..{MODE_MAX_HEIGHT}, Hz {MODE_MIN_HZ}..{MODE_MAX_HZ}."
                        ),
                        "type": "string",
                        "pattern": "^(auto|[0-9]{3,4}x[0-9]{3,4}@[0-9]{1,3})$",
                        "default": d.output.mode,
                        "x-options-in": "cards[path = output.card].connectors[name = <screen key>].modes[]",
                        "x-mode-bounds": {
                            "width": [MODE_MIN_WIDTH, MODE_MAX_WIDTH],
                            "height": [MODE_MIN_HEIGHT, MODE_MAX_HEIGHT],
                            "hz": [MODE_MIN_HZ, MODE_MAX_HZ]
                        }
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

    /// vstack#67: the box's connectors are listed as screens, any other key takes the same
    /// item, and the whole config's defaults are the schema's.
    #[test]
    fn the_config_schema_lists_the_boxs_connectors_as_screens() {
        let names = [
            "HDMI-A-1".to_string(),
            "HDMI-A-2".to_string(),
            "HDMI-A-3".to_string(),
        ];
        let s = config_schema(&names);
        let screens = &s["properties"]["screens"];
        let listed: Vec<&String> = screens["properties"].as_object().unwrap().keys().collect();
        assert_eq!(listed, ["HDMI-A-1", "HDMI-A-2", "HDMI-A-3"]);
        for n in &names {
            assert_eq!(screens["properties"][n], screen_schema(), "{n}");
        }
        assert_eq!(screens["additionalProperties"], screen_schema());
        assert_eq!(screens["maxProperties"], MAX_SCREENS);
        assert_eq!(
            screens["default"],
            serde_json::to_value(Config::default().screens).unwrap()
        );
        assert_eq!(s["properties"]["version"]["const"], CONFIG_VERSION);
        let mut top: Vec<&String> = s["properties"].as_object().unwrap().keys().collect();
        top.sort();
        assert_eq!(top, ["cpus", "screens", "version"]);
        // a box with no card lists none, and still takes any key
        let none = config_schema(&[]);
        assert!(none["properties"]["screens"]["properties"]
            .as_object()
            .unwrap()
            .is_empty());
        assert_eq!(
            none["properties"]["screens"]["additionalProperties"],
            screen_schema()
        );
    }

    /// vstack#51: the box-wide fields (the screens' items are checked below) are the config's,
    /// each with the config's default.
    #[test]
    fn the_top_level_names_every_config_field_with_its_default() {
        let s = config_schema(&[]);
        let d = serde_json::to_value(Config::default()).unwrap();
        let mut want: Vec<&String> = d.as_object().unwrap().keys().collect();
        let mut got: Vec<&String> = s["properties"].as_object().unwrap().keys().collect();
        want.sort();
        got.sort();
        assert_eq!(got, want);
        for k in want {
            assert_eq!(s["properties"][k]["default"], d[k], "{k}");
        }
    }

    /// vstack#51: what the cpus schema takes is what validate takes: whole cores 0..1023, at
    /// least one, none twice, or null.
    #[test]
    fn the_cpus_bounds_are_what_validate_takes() {
        let s = config_schema(&[]);
        let c = &s["properties"]["cpus"];
        assert_eq!(c["type"], json!(["array", "null"]));
        assert_eq!(c["items"]["type"], "integer");
        assert_eq!(c["items"]["minimum"], 0);
        assert_eq!(c["items"]["maximum"], crate::cpus::CPUS_MAX - 1);
        assert_eq!(c["minItems"], 1);
        assert_eq!(c["uniqueItems"], true);
        let with = |cpus: Option<Vec<u32>>| {
            Config {
                cpus,
                ..Config::default()
            }
            .validate()
        };
        assert_eq!(with(None), Ok(()));
        assert_eq!(with(Some(vec![0, crate::cpus::CPUS_MAX - 1])), Ok(()));
        // maximum + 1, minItems and uniqueItems refuse what validate refuses
        assert!(with(Some(vec![crate::cpus::CPUS_MAX])).is_err());
        assert!(with(Some(vec![])).is_err());
        assert!(with(Some(vec![2, 2])).is_err());
    }

    #[test]
    fn the_schema_names_every_config_field_and_no_other() {
        let mut want = vec![];
        paths(
            &serde_json::to_value(ScreenConfig::default()).unwrap(),
            "",
            &mut want,
        );
        let mut got = vec![];
        schema_paths(&screen_schema(), "", &mut got);
        // read but never written (vstack#76): listed so a client checking its body against the
        // schema still sends what the service takes
        want.push("audio.dante_channel".to_string());
        want.sort();
        got.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn every_default_is_the_configs_default() {
        let s = screen_schema();
        let mut leaves = vec![];
        schema_paths(&s, "", &mut leaves);
        let d = serde_json::to_value(ScreenConfig::default()).unwrap();
        for p in leaves {
            let f = field(&s, &p);
            if f.get("properties").is_some() {
                continue;
            }
            // a key the config never writes (the retired audio.dante_channel) indexes as null
            let want = p.split('.').fold(&d, |v, k| &v[k]);
            assert!(f.get("default").is_some(), "{p}: no default");
            assert_eq!(&f["default"], want, "{p}");
        }
    }

    #[test]
    fn bounds_are_what_validate_takes() {
        let s = screen_schema();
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
        let mut c = ScreenConfig::default();
        c.audio.latency_ms = LATENCY_MAX_MS;
        c.audio.gain_db = GAIN_MIN_DB;
        c.audio.limiter_ceiling_dbfs = Some(CEILING_MIN_DBFS);
        assert_eq!(c.validate(""), Ok(()));
        c.audio.latency_ms = LATENCY_MAX_MS + 1;
        assert!(c.validate("").is_err());
    }

    #[test]
    fn every_sync_listed_is_a_sync_and_every_sync_is_listed() {
        let s = screen_schema();
        let listed: Vec<Value> = field(&s, "audio.sync")["enum"].as_array().unwrap().clone();
        let all = [AudioSync::LowestLatency, AudioSync::LipSync];
        assert_eq!(
            listed,
            all.iter()
                .map(|v| serde_json::to_value(v).unwrap())
                .collect::<Vec<_>>()
        );
        for v in listed {
            let mut c = serde_json::to_value(ScreenConfig::default()).unwrap();
            c["audio"]["sync"] = v.clone();
            let c: ScreenConfig = serde_json::from_value(c).unwrap();
            assert_eq!(c.validate(""), Ok(()), "{v}");
        }
        // a file from before audio.sync still loads, on the default
        let mut old = serde_json::to_value(ScreenConfig::default()).unwrap();
        old["audio"].as_object_mut().unwrap().remove("sync");
        let c: ScreenConfig = serde_json::from_value(old).unwrap();
        assert_eq!(c.audio.sync, AudioSync::LowestLatency);
        let mut odd = serde_json::to_value(ScreenConfig::default()).unwrap();
        odd["audio"]["sync"] = "fast".into();
        assert!(serde_json::from_value::<ScreenConfig>(odd).is_err());
    }

    /// vstack#51: the stream choices are exactly the config's, each one taken.
    #[test]
    fn every_bandwidth_listed_is_a_bandwidth_and_every_bandwidth_is_listed() {
        let s = screen_schema();
        let listed: Vec<Value> = field(&s, "video.bandwidth")["enum"]
            .as_array()
            .unwrap()
            .clone();
        let all = [VideoBandwidth::Full, VideoBandwidth::Preview];
        assert_eq!(
            listed,
            all.iter()
                .map(|v| serde_json::to_value(v).unwrap())
                .collect::<Vec<_>>()
        );
        for (v, want) in listed.iter().zip(all) {
            let mut c = serde_json::to_value(ScreenConfig::default()).unwrap();
            c["video"]["bandwidth"] = v.clone();
            let c: ScreenConfig = serde_json::from_value(c).unwrap();
            assert_eq!(c.validate(""), Ok(()), "{v}");
            assert_eq!(c.video.bandwidth, want);
        }
        let mut odd = serde_json::to_value(ScreenConfig::default()).unwrap();
        odd["video"]["bandwidth"] = "lowest".into();
        assert!(serde_json::from_value::<ScreenConfig>(odd).is_err());
    }

    /// vstack#154: the libraries are exactly the config's, each one taken.
    #[test]
    fn every_library_listed_is_a_library_and_every_library_is_listed() {
        let s = screen_schema();
        let listed = field(&s, "video.library")["enum"].as_array().unwrap();
        let all = [VideoLibrary::Sdk, VideoLibrary::Nstack];
        assert_eq!(listed.len(), all.len());
        for (v, want) in listed.iter().zip(all) {
            let mut c = serde_json::to_value(ScreenConfig::default()).unwrap();
            c["video"]["library"] = v.clone();
            let c: ScreenConfig = serde_json::from_value(c).unwrap();
            assert_eq!(c.validate(""), Ok(()), "{v}");
            assert_eq!((c.video.library, want.name()), (want, v.as_str().unwrap()));
        }
    }

    /// vstack#76: the retired key is in the schema as null only, which is exactly what loads.
    #[test]
    fn the_retired_dante_channel_is_listed_as_null_only_and_loads_as_such() {
        let s = screen_schema();
        let f = field(&s, "audio.dante_channel");
        assert_eq!(f["type"], "null");
        assert_eq!(f["deprecated"], true);
        let mut c = serde_json::to_value(ScreenConfig::default()).unwrap();
        c["audio"]["dante_channel"] = Value::Null;
        assert!(serde_json::from_value::<ScreenConfig>(c.clone()).is_ok());
        c["audio"]["dante_channel"] = "strih:1".into();
        assert!(serde_json::from_value::<ScreenConfig>(c).is_err());
    }

    #[test]
    fn every_sound_source_listed_is_accepted() {
        let s = screen_schema();
        let listed = field(&s, "audio.source")["enum"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(listed, [Value::from("ndi"), Value::from("off")]);
        for v in listed {
            let mut c = serde_json::to_value(ScreenConfig::default()).unwrap();
            c["audio"]["source"] = v.clone();
            let c: ScreenConfig = serde_json::from_value(c).unwrap();
            assert_eq!(c.validate(""), Ok(()), "{v}");
        }
    }

    #[test]
    fn pickers_name_lists_the_sources_carry() {
        let s = screen_schema();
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
        let s = screen_schema();
        assert_eq!(
            field(&s, "output.mode")["pattern"],
            "^(auto|[0-9]{3,4}x[0-9]{3,4}@[0-9]{1,3})$"
        );
        let b = &field(&s, "output.mode")["x-mode-bounds"];
        assert_eq!(b["width"], json!([MODE_MIN_WIDTH, MODE_MAX_WIDTH]));
        assert_eq!(b["height"], json!([MODE_MIN_HEIGHT, MODE_MAX_HEIGHT]));
        assert_eq!(b["hz"], json!([MODE_MIN_HZ, MODE_MAX_HZ]));
        let ok = |f: &dyn Fn(&mut ScreenConfig)| {
            let mut c = ScreenConfig::default();
            f(&mut c);
            c.validate("")
        };
        assert_eq!(ok(&|c| c.output.mode = "1920x1080@50".into()), Ok(()));
        assert_eq!(ok(&|c| c.output.mode = "7680x4320@240".into()), Ok(()));
        // outside the bounds the pattern's digit counts let through: the bounds refuse it
        assert!(ok(&|c| c.output.mode = "9999x1080@50".into()).is_err());
    }

    #[test]
    fn a_screen_key_the_schema_takes_is_one_validate_takes() {
        // vstack#67 review: dcontroller's form must refuse a blank key, as validate does
        let s = config_schema(&[]);
        assert_eq!(
            s["properties"]["screens"]["propertyNames"]["pattern"],
            "[^\\s\\u0085]"
        );
        let with = |k: &str| Config {
            version: CONFIG_VERSION,
            cpus: None,
            screens: [(k.to_string(), ScreenConfig::default())].into(),
        };
        assert!(with("  ").validate().is_err());
        assert!(with("\u{85}").validate().is_err());
        assert!(with("HDMI-A-1").validate().is_ok());
    }

    #[test]
    fn what_the_patterns_refuse_validate_refuses_too() {
        let s = screen_schema();
        assert_eq!(field(&s, "video.ndi_source")["pattern"], "[^\\s\\u0085]");
        assert_eq!(
            field(&s, "output.card")["pattern"],
            "^(auto|/dev/dri/card[0-9]+)$"
        );
        let refused = |f: &dyn Fn(&mut ScreenConfig)| {
            let mut c = ScreenConfig::default();
            f(&mut c);
            c.validate("").is_err()
        };
        assert!(refused(&|c| c.video.ndi_source = Some("  ".into())));
        // NEL is no ECMA \\s, but trim() takes it: the pattern names it
        assert!(refused(&|c| c.video.ndi_source = Some("\u{85}".into())));
        assert!(refused(&|c| c.output.card = "/etc/passwd".into()));
        assert!(!refused(&|c| c.output.card = "/dev/dri/card1".into()));
        // pcm may be empty with the sound off (the schema does not require it)
        assert!(field(&s, "audio.pcm").get("minLength").is_none());
        assert!(!refused(&|c| {
            c.audio.source = AudioSource::Off;
            c.audio.pcm = String::new();
        }));
    }

    /// ECMA-262's `\s` (WhiteSpace: TAB VT FF SP NBSP ZWNBSP and Zs; LineTerminator: LF CR
    /// LS PS), as the spec lists it.
    fn ecma_space(c: char) -> bool {
        matches!(
            c,
            '\t' | '\u{b}'
                | '\u{c}'
                | ' '
                | '\u{a0}'
                | '\u{feff}'
                | '\n'
                | '\r'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
        )
    }

    #[test]
    fn the_non_space_pattern_and_blank_agree_on_every_character() {
        // `[^\s\u0085]` refuses a text of ECMA spaces and NEL only; validate's blank() must
        // call exactly those characters space
        for c in (0..=0x10ffff).filter_map(char::from_u32) {
            assert_eq!(
                blank(&c.to_string()),
                ecma_space(c) || c == '\u{85}',
                "U+{:04X}",
                c as u32
            );
        }
        assert!(blank(""));
        assert!(!blank(" a "));
    }
}
