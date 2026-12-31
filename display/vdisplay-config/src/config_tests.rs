use super::*;

#[test]
fn a_minimal_config_takes_the_defaults() {
    // a v1 file of nothing but its version is the default: one screen on the first connector
    for text in [
        r#"{"version": 1}"#,
        r#"{"version": 2, "screens": {"auto": {}}}"#,
    ] {
        let cfg = Config::from_json(text).unwrap();
        assert_eq!(cfg, Config::default(), "{text}");
    }
    let cfg = Config::default();
    assert_eq!(cfg.version, 2);
    assert_eq!(cfg.screens.keys().collect::<Vec<_>>(), ["auto"]);
    let s = &cfg.screens["auto"];
    assert!(s.enabled);
    assert_eq!(s.video.ndi_source, None);
    assert_eq!(s.audio.source, AudioSource::Ndi);
    assert_eq!(s.audio.pcm, "default");
    assert_eq!(s.audio.latency_ms, 60);
    assert_eq!(s.audio.gain_db, 0.0);
    assert_eq!(s.audio.limiter_ceiling_dbfs, Some(-1.0));
    assert_eq!(
        (s.output.card.as_str(), s.output.mode.as_str()),
        ("auto", "auto")
    );
    // a v2 file with no screens shows nothing (every port dark)
    let none = Config::from_json(r#"{"version": 2}"#).unwrap();
    assert!(none.screens.is_empty());
    assert_eq!(none.enabled().count(), 0);
}

#[test]
fn a_full_v1_config_loads_as_the_screen_of_its_connector() {
    let text = r#"{
        "version": 1,
        "video": {"ndi_source": "STRIH (program)"},
        "audio": {"source": "off", "dante_channel": null, "pcm": "hdmi:CARD=PCH,DEV=0",
                  "latency_ms": 80, "gain_db": 24.5, "limiter_ceiling_dbfs": null},
        "output": {"card": "/dev/dri/card1", "connector": "HDMI-A-1", "mode": "1920x1080@50"}
    }"#;
    let cfg = Config::from_json(text).unwrap();
    assert_eq!(cfg.version, CONFIG_VERSION);
    assert_eq!(cfg.screens.keys().collect::<Vec<_>>(), ["HDMI-A-1"]);
    let s = &cfg.screens["HDMI-A-1"];
    assert!(s.enabled);
    assert_eq!(s.video.ndi_source.as_deref(), Some("STRIH (program)"));
    assert_eq!(s.audio.source, AudioSource::Off);
    assert_eq!(s.audio.gain_db, 24.5);
    assert_eq!(s.audio.limiter_ceiling_dbfs, None);
    assert_eq!(
        s.output,
        OutputSettings {
            card: "/dev/dri/card1".into(),
            mode: "1920x1080@50".into()
        }
    );
    // saved as version 2, which reads back the same
    let saved = cfg.to_json();
    assert!(saved.contains("\"version\": 2"), "{saved}");
    assert!(!saved.contains("connector"), "{saved}");
    assert_eq!(Config::from_json(&saved).unwrap(), cfg);
    assert!(saved.ends_with("}\n"));
    // a v1 file is checked by the same rules, on its one screen
    let err = Config::from_json(r#"{"version": 1, "audio": {"gain_db": 99}}"#).unwrap_err();
    assert!(err.starts_with("screens.auto.audio.gain_db 99"), "{err}");
}

/// vstack#67: the screens of a v2 file, each its own, keyed by connector.
#[test]
fn a_v2_config_holds_a_screen_per_connector() {
    let text = r#"{"version": 2, "screens": {
        "HDMI-A-2": {"video": {"ndi_source": "B"}, "audio": {"pcm": "hdmi:CARD=PCH,DEV=1"}},
        "HDMI-A-1": {"video": {"ndi_source": "A"}},
        "HDMI-A-3": {"enabled": false}
    }}"#;
    let cfg = Config::from_json(text).unwrap();
    // in key order whatever the file's order (a stable ETag)
    assert_eq!(
        cfg.screens.keys().collect::<Vec<_>>(),
        ["HDMI-A-1", "HDMI-A-2", "HDMI-A-3"]
    );
    assert_eq!(cfg.screens["HDMI-A-2"].audio.pcm, "hdmi:CARD=PCH,DEV=1");
    assert_eq!(
        cfg.enabled().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["HDMI-A-1", "HDMI-A-2"]
    );
    assert_eq!(Config::from_json(&cfg.to_json()).unwrap(), cfg);
    let err =
        Config::from_json(r#"{"version": 2, "screens": {"A": {"output": {"connector": "x"}}}}"#)
            .unwrap_err();
    assert!(err.contains("connector"), "{err}");
}

#[test]
fn the_screens_are_checked_by_key_and_each_by_its_rules() {
    let with = |keys: &[&str]| Config {
        version: CONFIG_VERSION,
        cpus: None,
        screens: keys
            .iter()
            .map(|k| (k.to_string(), ScreenConfig::default()))
            .collect(),
    };
    assert_eq!(with(&["HDMI-A-1", "HDMI-A-2", "auto"]).validate(), Ok(()));
    assert_eq!(
        with(&["HDMI-A-1", "hdmi-a-1"]).validate().unwrap_err(),
        "screens.hdmi-a-1: a second screen on the same connector"
    );
    assert!(with(&[" "])
        .validate()
        .unwrap_err()
        .starts_with("screens: an empty key"));
    assert!(with(&[""])
        .validate()
        .unwrap_err()
        .starts_with("screens: an empty key"));
    let eight: Vec<String> = (1..=MAX_SCREENS).map(|i| format!("HDMI-A-{i}")).collect();
    let eight: Vec<&str> = eight.iter().map(String::as_str).collect();
    assert_eq!(with(&eight).validate(), Ok(()));
    let mut nine = eight.clone();
    nine.push("DP-1");
    assert_eq!(
        with(&nine).validate().unwrap_err(),
        format!("screens: 9 screens, at most {MAX_SCREENS}")
    );
    let mut cfg = with(&["HDMI-A-1", "HDMI-A-2"]);
    cfg.screens.get_mut("HDMI-A-2").unwrap().audio.gain_db = 41.0;
    assert!(
        cfg.validate()
            .unwrap_err()
            .starts_with("screens.HDMI-A-2.audio.gain_db 41"),
        "{:?}",
        cfg.validate()
    );
    // a dark screen is checked too: it can be switched on any moment
    cfg.screens.get_mut("HDMI-A-2").unwrap().enabled = false;
    assert!(cfg.validate().is_err());
    for v in [0, 3] {
        let c = Config {
            version: v,
            ..Config::default()
        };
        assert!(
            c.validate()
                .unwrap_err()
                .starts_with(&format!("version {v}")),
            "{v}"
        );
    }
    let err = Config::from_json(r#"{"version": 3}"#).unwrap_err();
    assert!(err.starts_with("version 3"), "{err}");
}

#[test]
fn an_unknown_field_is_refused_not_ignored() {
    let err =
        Config::from_json(r#"{"version": 1, "output": {"conector": "HDMI-A-1"}}"#).unwrap_err();
    assert!(err.contains("conector"), "{err}");
}

#[test]
fn each_rule_names_its_field() {
    type Break = fn(&mut ScreenConfig);
    let cases: [(&str, Break); 9] = [
        ("video.ndi_source", |c| {
            c.video.ndi_source = Some("  ".into())
        }),
        ("audio.pcm", |c| c.audio.pcm = " ".into()),
        ("audio.latency_ms 4", |c| c.audio.latency_ms = 4),
        ("audio.latency_ms 1001", |c| c.audio.latency_ms = 1001),
        ("audio.gain_db -60.5", |c| c.audio.gain_db = -60.5),
        ("audio.gain_db 40.5", |c| c.audio.gain_db = 40.5),
        ("audio.limiter_ceiling_dbfs -20.5", |c| {
            c.audio.limiter_ceiling_dbfs = Some(-20.5)
        }),
        ("audio.limiter_ceiling_dbfs 0.5", |c| {
            c.audio.limiter_ceiling_dbfs = Some(0.5)
        }),
        ("output.card", |c| c.output.card = "".into()),
    ];
    for (field, break_it) in cases {
        let mut cfg = ScreenConfig::default();
        break_it(&mut cfg);
        let err = cfg.validate("").unwrap_err();
        assert!(err.starts_with(field), "{field}: {err}");
    }
    let mut cfg = ScreenConfig::default();
    cfg.output.mode = "1920x1080".into();
    assert!(cfg.validate("").unwrap_err().starts_with("output.mode"));
}

#[test]
fn each_bound_itself_is_allowed() {
    let mut cfg = ScreenConfig::default();
    cfg.audio.latency_ms = LATENCY_MIN_MS;
    cfg.audio.gain_db = GAIN_MIN_DB;
    cfg.audio.limiter_ceiling_dbfs = Some(CEILING_MIN_DBFS);
    cfg.validate("").unwrap();
    cfg.audio.latency_ms = LATENCY_MAX_MS;
    cfg.audio.gain_db = GAIN_MAX_DB;
    cfg.audio.limiter_ceiling_dbfs = Some(CEILING_MAX_DBFS);
    cfg.validate("").unwrap();
    // Audio off needs no device.
    cfg.audio.source = AudioSource::Off;
    cfg.audio.pcm = String::new();
    cfg.validate("").unwrap();
}

#[test]
fn a_mode_is_auto_or_inside_the_bounds() {
    assert_eq!(parse_output_mode("auto"), Ok(None));
    assert_eq!(
        parse_output_mode("1920x1080@50"),
        Ok(Some(OutputMode {
            width: 1920,
            height: 1080,
            refresh_hz: 50
        }))
    );
    let lo = format!("{MODE_MIN_WIDTH}x{MODE_MIN_HEIGHT}@{MODE_MIN_HZ}");
    let hi = format!("{MODE_MAX_WIDTH}x{MODE_MAX_HEIGHT}@{MODE_MAX_HZ}");
    assert!(parse_output_mode(&lo).unwrap().is_some());
    assert!(parse_output_mode(&hi).unwrap().is_some());
    for bad in [
        "1920x1080",
        "1920@50",
        "x1080@50",
        "1920x@50",
        "1920x1080@",
        "+1920x1080@50",
        "1920x1080@5o",
        "AUTO",
        "99999999999x1080@50",
    ] {
        assert!(
            parse_output_mode(bad).unwrap_err().contains("expected"),
            "{bad}"
        );
    }
    for out in [
        format!("{}x{MODE_MIN_HEIGHT}@{MODE_MIN_HZ}", MODE_MIN_WIDTH - 1),
        format!("{}x{MODE_MIN_HEIGHT}@{MODE_MIN_HZ}", MODE_MAX_WIDTH + 1),
        format!("{MODE_MIN_WIDTH}x{}@{MODE_MIN_HZ}", MODE_MIN_HEIGHT - 1),
        format!("{MODE_MIN_WIDTH}x{}@{MODE_MIN_HZ}", MODE_MAX_HEIGHT + 1),
        format!("{MODE_MIN_WIDTH}x{MODE_MIN_HEIGHT}@{}", MODE_MIN_HZ - 1),
        format!("{MODE_MIN_WIDTH}x{MODE_MIN_HEIGHT}@{}", MODE_MAX_HZ + 1),
    ] {
        assert!(
            parse_output_mode(&out).unwrap_err().contains("outside"),
            "{out}"
        );
    }
}

#[test]
fn each_part_of_the_config_reopens_only_its_own_side() {
    let base = ScreenConfig::default();
    let mut video = base.clone();
    video.video.ndi_source = Some("STRIH-SNV (program)".into());
    let mut sound = base.clone();
    sound.audio.gain_db = 6.0;
    let mut picture = base.clone();
    picture.output.mode = "1920x1080@50".into();
    // vstack#51: the stream taken is the input's alone
    let mut bandwidth = base.clone();
    bandwidth.video.bandwidth = VideoBandwidth::Preview;
    // vstack#215: the buffers have the size of the part, so the output is opened anew
    let mut part = base.clone();
    part.video.part = Some("860x360+0+0".parse().unwrap());
    let flags = |new: &ScreenConfig| {
        (
            base.reconnects(new),
            base.reconfigures_sound(new),
            base.reconfigures_picture(new),
        )
    };
    assert_eq!(flags(&base), (false, false, false));
    assert_eq!(flags(&video), (true, false, false));
    assert_eq!(flags(&bandwidth), (true, false, false));
    assert_eq!(flags(&sound), (false, true, false));
    assert_eq!(flags(&picture), (false, false, true));
    assert_eq!(flags(&part), (true, false, true));
}

#[test]
fn the_card_is_auto_or_a_drm_card_node_only() {
    for ok in ["auto", "/dev/dri/card0", "/dev/dri/card12"] {
        assert!(is_card(ok), "{ok}");
    }
    for bad in [
        "",
        "/dev/dri/card",
        "/dev/dri/card1a",
        "/dev/dri/renderD128",
        "/etc/shadow",
        "/dev/dri/card0/../../sda",
        "AUTO",
    ] {
        assert!(!is_card(bad), "{bad}");
        let mut cfg = ScreenConfig::default();
        cfg.output.card = bad.into();
        assert!(
            cfg.validate("").unwrap_err().starts_with("output.card"),
            "{bad}"
        );
    }
}

#[test]
fn rates_are_per_second_over_the_window() {
    let before = Totals {
        video_received: 100,
        video_presented: 90,
        video_dropped: 1,
        video_unreadable: 0,
        audio_frames: 1000,
        audio_underruns: 0,
        audio_overruns: 0,
        audio_reopen_drops: 0,
        audio_pauses_sender: 0,
        audio_pauses_way: 0,
        av_corrections: 0,
        wall_apart: 0,
        wall_late: 0,
        minor_faults: 1_000,
        cpu_us: 3_000_000,
    };
    let now = Totals {
        video_received: 200,
        video_presented: 190,
        video_dropped: 3,
        video_unreadable: 0,
        audio_frames: 1094,
        audio_underruns: 2,
        audio_overruns: 0,
        audio_reopen_drops: 0,
        audio_pauses_sender: 0,
        audio_pauses_way: 0,
        av_corrections: 0,
        wall_apart: 3,
        wall_late: 5,
        minor_faults: 5_000,
        // 0.7 s of CPU over the 2 s: 35 % of one core
        cpu_us: 3_700_000,
    };
    let r = Rates::between(before, now, 2.0);
    assert_eq!(
        r,
        Rates {
            video_received_fps: 50.0,
            video_presented_fps: 50.0,
            video_dropped_ps: 1.0,
            wall_apart_ps: 1.5,
            wall_late_ps: 2.5,
            audio_frames_ps: 47.0,
            audio_underruns_ps: 1.0,
            minor_faults_ps: 2_000.0,
            cpu_pct: 35.0,
            draw_median_us: None,
            draw_p99_us: None,
        }
    );
    assert_eq!(Rates::between(before, now, 0.0), Rates::default());
    // A counter that went backwards (never in practice) reads 0, not a wrap.
    assert_eq!(Rates::between(now, before, 1.0).video_received_fps, 0.0);
}

#[test]
fn the_etag_follows_the_content() {
    let a = Config::default();
    let mut b = Config::default();
    assert_eq!(a.etag(), b.etag(), "equal configs, equal tags");
    b.screens.get_mut("auto").unwrap().audio.gain_db = 6.0;
    assert_ne!(a.etag(), b.etag());
    let t = a.etag();
    assert!(
        t.starts_with('"') && t.ends_with('"') && t.len() == 18,
        "{t}"
    );
    // pinned: the FNV-1a constants and the JSON shape decide the tag
    assert_eq!(a.etag(), Config::from_json(&a.to_json()).unwrap().etag());
}

#[test]
fn the_default_configs_etag_is_pinned() {
    // A changed hash, or a changed JSON shape (field order, pretty print), changes every tag a
    // client holds: that must be a deliberate change. (Also what the live service sent on dev1.)
    // v0.1.36 added audio.sync (vstack#51): the default's tag moved from "252a8d5241f6f686".
    // v0.1.39 added video.bandwidth (vstack#51): it moved from "3d1a26ddd36e2a86".
    // v0.1.41 config version 2, screens keyed by connector (vstack#67): from "fb29d5ad2e0e6e78".
    // v0.1.43 added cpus (vstack#51, the box's CPU set): from "08b9d1c2c8cf6bc8".
    // v0.1.46 stopped writing the retired audio.dante_channel (vstack#76): from "e3cc0d846433dfd8".
    // v1.9.28 added video.wall_reserve_ms (vstack#130): from "f3dea17bc031fa21".
    // v1.9.37 added video.return_wait_s (vstack#148): from "3b353131a642faa4".
    // v1.9.41 added video.library (vstack#154): from "fe5a47cbdf5a5722".
    // v2.0.4 made nstack that library's default (vstack#101): from "26b6d0cfdcc507eb".
    // v2.3.0 stopped writing the retired video.library (vstack#154): from "f9e18225d268a125", back to
    // the tag from before it.
    // v2.14.0 added video.part (vstack#215): from "fe5a47cbdf5a5722".
    assert_eq!(Config::default().etag(), "\"6af0ce24e7d33e64\"");
}

#[test]
fn the_etag_is_fnv_1a_of_the_json() {
    // FNV-1a 64 of the JSON bytes, computed here independently
    let c = Config::default();
    let mut h: u64 = 14695981039346656037;
    for b in c.to_json().as_bytes() {
        h = (h ^ *b as u64).wrapping_mul(1099511628211);
    }
    assert_eq!(c.etag(), format!("\"{h:016x}\""));
}

#[test]
fn a_listed_mode_reads_as_output_mode_takes_it() {
    assert_eq!(mode_text(1920, 1080, 50), "1920x1080@50");
    // every listed mode is one output.mode accepts
    for (w, h, hz) in [(1920, 1080, 50), (1280, 720, 60), (3840, 2160, 30)] {
        let m = parse_output_mode(&mode_text(w, h, hz)).unwrap().unwrap();
        assert_eq!((m.width, m.height, m.refresh_hz), (w, h, hz));
    }
}

#[test]
fn if_match_takes_star_a_list_and_never_a_weak_tag() {
    let c = Config::default();
    let t = c.etag();
    assert!(c.if_match_allows(&t));
    assert!(c.if_match_allows(&format!(" {t} ")));
    assert!(c.if_match_allows("*"));
    assert!(c.if_match_allows(&format!("\"0000000000000000\", {t}")));
    assert!(!c.if_match_allows("\"0000000000000000\""));
    assert!(
        !c.if_match_allows(&format!("W/{t}")),
        "weak tags never match"
    );
    assert!(!c.if_match_allows(""));
}

#[test]
fn only_a_mode_output_mode_takes_is_listed() {
    assert_eq!(listed_mode(1920, 1080, 50).as_deref(), Some("1920x1080@50"));
    assert!(listed_mode(MODE_MAX_WIDTH, MODE_MAX_HEIGHT, MODE_MAX_HZ).is_some());
    assert_eq!(listed_mode(MODE_MAX_WIDTH + 1, 1080, 60), None);
    assert_eq!(listed_mode(640, MODE_MIN_HEIGHT - 1, 60), None);
    assert_eq!(listed_mode(1920, 1080, 0), None);
}

#[test]
fn a_connectors_list_keeps_its_progressive_modes_in_order() {
    let modes = [
        (1920, 1080, 60, false),
        (1920, 1080, 50, true),
        (9000, 1080, 60, false),
        (1280, 720, 50, false),
    ];
    assert_eq!(listed_modes(modes), ["1920x1080@60", "1280x720@50"]);
}

#[test]
fn a_listings_failures_are_named_and_the_rest_kept() {
    let items: Vec<Result<u8, &str>> = vec![Ok(1), Err("busy"), Ok(2), Err("gone")];
    let (ok, errors) = split_read(items, "alsa");
    assert_eq!(ok, [1, 2]);
    assert_eq!(errors, ["alsa: busy", "alsa: gone"]);
}

/// vstack#51: `video.bandwidth` is `full` or `preview`, `full` when a file leaves it out (a file
/// from before it still loads), anything else refused with the field named.
#[test]
fn the_bandwidth_is_full_or_preview_and_full_by_default() {
    assert_eq!(
        ScreenConfig::default().video.bandwidth,
        VideoBandwidth::Full
    );
    let c = Config::from_json(r#"{"version": 1, "video": {"ndi_source": null}}"#).unwrap();
    assert_eq!(c.screens["auto"].video.bandwidth, VideoBandwidth::Full);
    let c = Config::from_json(r#"{"version": 1, "video": {"bandwidth": "preview"}}"#).unwrap();
    assert_eq!(c.screens["auto"].video.bandwidth, VideoBandwidth::Preview);
    assert!(
        c.to_json().contains("\"bandwidth\": \"preview\""),
        "{}",
        c.to_json()
    );
    for b in [VideoBandwidth::Full, VideoBandwidth::Preview] {
        let mut c = Config::default();
        c.screens.get_mut("auto").unwrap().video.bandwidth = b;
        assert_eq!(Config::from_json(&c.to_json()).unwrap(), c);
        assert_eq!(
            serde_json::to_value(b).unwrap(),
            serde_json::Value::from(b.name())
        );
    }
    for bad in [r#""lowest""#, r#""Full""#, "100", "null"] {
        let text = format!(r#"{{"version": 1, "video": {{"bandwidth": {bad}}}}}"#);
        let err = Config::from_json(&text).unwrap_err();
        // serde names a wrong word's variant; a number or null is refused as no enum value (a
        // parsed value says "invalid type" where text says "expected value")
        assert!(
            err.contains("unknown variant") || err.contains("invalid type"),
            "{bad}: {err}"
        );
    }
}

/// vstack#154: which library receives was a setting from v1.9.41 to v2.2.0. Files, camera-box's installer
/// and dcontroller PUTs still name one: it is read, whatever it says, and never written back.
#[test]
fn the_retired_library_is_read_and_never_written_back() {
    for library in [r#""sdk""#, r#""nstack""#, r#""quic""#, "null"] {
        let v2 = format!(
            r#"{{"version": 2, "screens": {{"auto": {{"video": {{"library": {library}}}}}}}}}"#
        );
        let v1 = format!(r#"{{"version": 1, "video": {{"library": {library}}}}}"#);
        for text in [v1, v2] {
            assert_eq!(Config::from_json(&text), Ok(Config::default()), "{text}");
            let file = Config::from_file(&text);
            assert_eq!(file, Ok((Config::default(), vec![])), "no word: {text}");
        }
    }
    let saved = Config::default().to_json();
    assert!(!saved.contains("library"), "{saved}");
}

#[test]
fn auto_is_a_key_only_in_lower_case() {
    // vstack#67 review: the open takes `auto` exactly, so "AUTO" would be looked up as a
    // connector name and retried as not found for ever; validate refuses it by name
    for k in ["Auto", "AUTO", "aUTO"] {
        let cfg = Config {
            version: CONFIG_VERSION,
            cpus: None,
            screens: [(k.to_string(), ScreenConfig::default())].into(),
        };
        assert_eq!(
            cfg.validate().unwrap_err(),
            format!("screens.{k}: write auto in lower case (or name a DRM connector)")
        );
    }
}

/// vstack#51 (cam1, 10.12.2026): the box's CPU set is part of the config, `null` by default
/// (every core the service was started with); a file from before it still loads.
#[test]
fn the_cpu_set_is_a_box_setting_null_by_default() {
    assert_eq!(Config::default().cpus, None);
    let v = serde_json::to_value(Config::default()).unwrap();
    // written out as null (a reader sees the key), never left out
    assert!(v.as_object().unwrap().contains_key("cpus"));
    assert_eq!(v["cpus"], serde_json::Value::Null);
    let set = Config::from_json(r#"{"version": 2, "cpus": [0, 1], "screens": {}}"#).unwrap();
    assert_eq!(set.cpus, Some(vec![0, 1]));
    assert_eq!(Config::from_json(&set.to_json()).unwrap(), set);
    // a change of the set is a new revision
    assert_ne!(
        set.etag(),
        Config {
            cpus: None,
            ..set.clone()
        }
        .etag()
    );
    // a v2 file without it and a v1 file load on null
    assert_eq!(
        Config::from_json(r#"{"version": 2, "screens": {}}"#)
            .unwrap()
            .cpus,
        None
    );
    assert_eq!(Config::from_json(r#"{"version": 1}"#).unwrap().cpus, None);
    // a v1 file never had it: still a foreign key there
    assert!(Config::from_json(r#"{"version": 1, "cpus": [0]}"#).is_err());
    // validate's rules name the field
    for (json, want) in [
        (r#"{"version": 2, "cpus": []}"#, "cpus: empty"),
        (
            r#"{"version": 2, "cpus": [0, 0]}"#,
            "cpus: core 0 listed twice",
        ),
        (
            r#"{"version": 2, "cpus": [1024]}"#,
            "cpus: core 1024 outside 0..1023",
        ),
    ] {
        let e = Config::from_json(json).unwrap_err();
        assert!(e.starts_with(want), "{json}: {e}");
    }
    assert!(Config::from_json(r#"{"version": 2, "cpus": [-1]}"#).is_err());
    assert!(Config::from_json(r#"{"version": 2, "cpus": "0-1"}"#).is_err());
}

/// vstack#76 (owner 15.12.2026): no Dante inside vdisplay. Files and dcontroller PUTs written
/// before carry `"dante_channel": null`: they still load, and the key is never written back.
#[test]
fn a_retired_null_dante_channel_still_loads_and_is_never_written_back() {
    let text = r#"{"version": 2, "screens": {"HDMI-A-1": {
        "audio": {"source": "ndi", "dante_channel": null, "pcm": "hdmi:CARD=PCH,DEV=0"}}}}"#;
    let cfg = Config::from_json(text).unwrap();
    assert_eq!(cfg.screens["HDMI-A-1"].audio.source, AudioSource::Ndi);
    let saved = serde_json::to_string(&cfg).unwrap();
    assert!(!saved.contains("dante"), "{saved}");
    assert_eq!(Config::from_json(&saved).unwrap(), cfg);
}

#[test]
fn a_dante_source_or_channel_is_refused_and_named() {
    for (audio, names) in [
        (r#"{"source": "dante"}"#, "unknown variant `dante`"),
        (r#"{"dante_channel": "strih:1"}"#, "dante_channel: retired"),
    ] {
        let text = format!(r#"{{"version": 2, "screens": {{"auto": {{"audio": {audio}}}}}}}"#);
        let err = Config::from_json(&text).unwrap_err();
        assert!(err.contains(names), "{audio}: {err}");
    }
}

#[test]
fn the_wait_after_a_loss_is_twenty_seconds_unless_set() {
    let of = |video: &str| {
        let text = format!(r#"{{"version": 2, "screens": {{"DP-1": {{"video": {video}}}}}}}"#);
        Config::from_json(&text).map(|c| c.screens["DP-1"].video.return_wait_s)
    };
    // a file from before the setting has it too
    assert_eq!(of("{}"), Ok(Some(20)));
    assert_eq!(VideoSettings::default().return_wait_s, Some(20));
    assert_eq!(of(r#"{"return_wait_s": null}"#), Ok(None));
    for s in [1, 60] {
        assert_eq!(of(&format!(r#"{{"return_wait_s": {s}}}"#)), Ok(Some(s)));
    }
    for s in [0, 61] {
        let e = of(&format!(r#"{{"return_wait_s": {s}}}"#)).unwrap_err();
        assert!(e.contains("screens.DP-1.video.return_wait_s"), "{e}");
    }
}

#[test]
fn a_part_is_its_size_and_its_corner() {
    let part: Part = "860x360+1720+4".parse().unwrap();
    let is = Part {
        width: 860,
        height: 360,
        x: 1720,
        y: 4,
    };
    assert_eq!(part, is);
    assert_eq!(part.to_string(), "860x360+1720+4");
    for ok in ["16x16+0+0", "8192x8192+8192+8192", "860x361+0+1"] {
        assert!(ok.parse::<Part>().is_ok(), "{ok}");
    }
    for (bad, says) in [
        ("", "expected WxH+X+Y"),
        ("860x360", "expected WxH+X+Y"),
        ("860x360+0", "expected WxH+X+Y"),
        ("860x360+0+0+0", "expected WxH+X+Y"),
        ("860x360+-2+0", "expected WxH+X+Y"),
        ("x360+0+0", "expected WxH+X+Y"),
        ("860x360+0+99999999999", "expected WxH+X+Y"),
        ("14x360+0+0", "16 to 8192"),
        ("860x15+0+0", "16 to 8192"),
        ("8194x360+0+0", "16 to 8192"),
        ("860x8193+0+0", "16 to 8192"),
        ("860x360+8194+0", "up to 8192"),
        ("860x360+0+8193", "up to 8192"),
        ("861x360+0+0", "must be even"),
        ("860x360+1+0", "must be even"),
    ] {
        let e = bad.parse::<Part>().unwrap_err();
        assert!(e.contains(says) && e.contains("video.part"), "{bad}: {e}");
    }
}

#[test]
fn a_part_is_inside_a_picture_up_to_its_last_row_and_column() {
    let part: Part = "860x360+1720+4".parse().unwrap();
    assert!(part.within(2580, 364));
    assert!(part.within(3840, 2160));
    assert!(!part.within(2579, 364));
    assert!(!part.within(2580, 363));
}

#[test]
fn a_screen_takes_its_part_as_text_and_the_whole_picture_without_one() {
    let of = |video: &str| {
        let text = format!(r#"{{"version": 2, "screens": {{"DP-1": {{"video": {video}}}}}}}"#);
        Config::from_json(&text).map(|c| c.screens["DP-1"].video.part.map(|p| p.to_string()))
    };
    assert_eq!(of("{}"), Ok(None));
    assert_eq!(of(r#"{"part": null}"#), Ok(None));
    let third = "860x360+860+0";
    assert_eq!(
        of(&format!(r#"{{"part": "{third}"}}"#)),
        Ok(Some(third.into()))
    );
    assert!(of(r#"{"part": "left"}"#)
        .unwrap_err()
        .contains("video.part"));
    // what is written is what is read
    let mut c = Config::default();
    c.screens.values_mut().next().unwrap().video.part = Some(third.parse().unwrap());
    assert!(c.to_json().contains(&format!("\"part\": \"{third}\"")));
    assert_eq!(Config::from_json(&c.to_json()), Ok(c));
}

fn wall(of: &[(&str, Option<u32>)]) -> Config {
    let mut cfg = Config::default();
    cfg.screens.clear();
    for (key, ms) in of {
        let mut s = ScreenConfig::default();
        s.video.wall_reserve_ms = *ms;
        s.audio.source = AudioSource::Off;
        cfg.screens.insert(key.to_string(), s);
    }
    cfg
}

#[test]
fn a_wall_has_one_reserve_and_no_sound() {
    let ok = [
        ("HDMI-A-1", Some(30)),
        ("HDMI-A-2", Some(30)),
        ("DP-1", None),
    ];
    assert_eq!(wall(&ok).validate(), Ok(()));
    for ms in [5, 100] {
        assert_eq!(wall(&[("DP-1", Some(ms))]).validate(), Ok(()));
    }
    for ms in [4, 101] {
        let e = wall(&[("DP-1", Some(ms))]).validate().unwrap_err();
        assert!(e.contains("screens.DP-1.video.wall_reserve_ms"), "{e}");
    }
    let mut two = wall(&[("DP-1", Some(30)), ("DP-2", Some(40))]);
    let e = two.validate().unwrap_err();
    assert!(e.contains("DP-2") && e.contains("30 ms on DP-1"), "{e}");
    // a dark port is no part of it
    two.screens.get_mut("DP-2").unwrap().enabled = false;
    assert_eq!(two.validate(), Ok(()));
    two.screens.get_mut("DP-1").unwrap().audio.source = AudioSource::Ndi;
    let e = two.validate().unwrap_err();
    assert!(e.contains("audio.source"), "{e}");
}

/// vstack#159: a file that a newer version saved, after a step back to this one.
#[test]
fn a_file_is_read_without_what_is_not_known_and_a_put_is_not() {
    let mut ours = Config {
        cpus: Some(vec![1, 2]),
        ..Config::default()
    };
    let mut screen = ScreenConfig::default();
    screen.video.ndi_source = Some("STRIH-SNV (program)".into());
    ours.screens.insert("HDMI-A-2".into(), screen);
    let nothing = Vec::<String>::new();
    assert_eq!(
        Config::from_file(&ours.to_json()),
        Ok((ours.clone(), nothing.clone()))
    );

    let mut newer: serde_json::Value = serde_json::from_str(&ours.to_json()).unwrap();
    newer["sleep"] = serde_json::json!({"at": "22:00"});
    newer["screens"]["HDMI-A-2"]["video"]["sharpness"] = 3.into();
    newer["screens"]["auto"]["zoom"] = 1.into();
    let left_out = [
        "screens.HDMI-A-2.video.sharpness",
        "screens.auto.zoom",
        "sleep",
    ];
    let read = Config::from_file(&newer.to_string());
    assert_eq!(read, Ok((ours, left_out.map(String::from).to_vec())));
    let put = Config::from_json(&newer.to_string()).unwrap_err();
    assert!(put.contains("unknown field"), "{put}");

    // a retired key is known: empty it is no reason for a word
    let retired = r#"{"version": 2, "screens": {"auto": {"audio": {"dante_channel": null}}}}"#;
    let read = Config::from_file(retired);
    assert_eq!(read, Ok((Config::default(), nothing.clone())));

    // the format of before, and one that is not known
    let v1 = r#"{"version": 1, "audio": {"gain_db": 12}}"#;
    let from_json = Config::from_json(v1).unwrap();
    assert_eq!(Config::from_file(v1), Ok((from_json, nothing)));
    let v3 = Config::from_file(r#"{"version": 3, "sleep": 1}"#).unwrap_err();
    assert!(v3.starts_with("version 3: this build reads"), "{v3}");
    // what was left out may be why the rest does not fit
    assert!(v3.ends_with(" (left out before: sleep)"), "{v3}");
    let v3 = Config::from_file(r#"{"version": 3}"#).unwrap_err();
    assert!(!v3.contains("left out"), "{v3}");
}

/// vstack#159: one screen's choice that a newer version has must not cost all screens their settings.
#[test]
fn a_choice_that_is_not_known_is_left_out_of_a_file_too() {
    let newer = r#"{"version": 2, "screens": {"auto": {"video": {"ndi_source": "ONE (a)",
        "bandwidth": "third", "return_wait_s": 5}}}}"#;
    let (config, left_out) = Config::from_file(newer).unwrap();
    let video = &config.screens["auto"].video;
    assert_eq!(video.ndi_source.as_deref(), Some("ONE (a)"));
    assert_eq!(video.return_wait_s, Some(5));
    assert_eq!(video.bandwidth, VideoBandwidth::default());
    assert_eq!(left_out, [r#"screens.auto.video.bandwidth ("third")"#]);
    let put = Config::from_json(newer).unwrap_err();
    assert!(put.contains("unknown variant `third`"), "{put}");
}
