use super::*;

#[test]
fn a_minimal_config_takes_the_defaults() {
    let cfg = Config::from_json(r#"{"version": 1}"#).unwrap();
    assert_eq!(cfg, Config::default());
    assert_eq!(cfg.video.ndi_source, None);
    assert_eq!(cfg.audio.source, AudioSource::Ndi);
    assert_eq!(cfg.audio.pcm, "default");
    assert_eq!(cfg.audio.latency_ms, 60);
    assert_eq!(cfg.audio.gain_db, 0.0);
    assert_eq!(cfg.audio.limiter_ceiling_dbfs, Some(-1.0));
    assert_eq!(
        (
            cfg.output.card.as_str(),
            cfg.output.connector.as_str(),
            cfg.output.mode.as_str()
        ),
        ("auto", "auto", "auto")
    );
}

#[test]
fn a_full_config_round_trips() {
    let text = r#"{
        "version": 1,
        "video": {"ndi_source": "STRIH (program)"},
        "audio": {"source": "off", "dante_channel": "strih:1", "pcm": "hdmi:CARD=PCH,DEV=0",
                  "latency_ms": 80, "gain_db": 24.5, "limiter_ceiling_dbfs": null},
        "output": {"card": "/dev/dri/card1", "connector": "HDMI-A-1", "mode": "1920x1080@50"}
    }"#;
    let cfg = Config::from_json(text).unwrap();
    assert_eq!(cfg.video.ndi_source.as_deref(), Some("STRIH (program)"));
    assert_eq!(cfg.audio.source, AudioSource::Off);
    assert_eq!(cfg.audio.dante_channel.as_deref(), Some("strih:1"));
    assert_eq!(cfg.audio.gain_db, 24.5);
    assert_eq!(cfg.audio.limiter_ceiling_dbfs, None);
    assert_eq!(cfg.output.mode, "1920x1080@50");
    assert_eq!(Config::from_json(&cfg.to_json()).unwrap(), cfg);
    assert!(cfg.to_json().ends_with("}\n"));
}

#[test]
fn an_unknown_field_is_refused_not_ignored() {
    let err =
        Config::from_json(r#"{"version": 1, "output": {"conector": "HDMI-A-1"}}"#).unwrap_err();
    assert!(err.contains("conector"), "{err}");
}

#[test]
fn each_rule_names_its_field() {
    type Break = fn(&mut Config);
    let cases: [(&str, Break); 12] = [
        ("version 2", |c| c.version = 2),
        ("video.ndi_source", |c| {
            c.video.ndi_source = Some("  ".into())
        }),
        ("audio.source dante", |c| {
            c.audio.source = AudioSource::Dante;
            c.audio.dante_channel = Some("strih:1".into())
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
        ("output.connector", |c| c.output.connector = " ".into()),
    ];
    for (field, break_it) in cases {
        let mut cfg = Config::default();
        break_it(&mut cfg);
        let err = cfg.validate().unwrap_err();
        assert!(err.starts_with(field), "{field}: {err}");
    }
    let mut cfg = Config::default();
    cfg.output.mode = "1920x1080".into();
    assert!(cfg.validate().unwrap_err().starts_with("output.mode"));
}

#[test]
fn each_bound_itself_is_allowed() {
    let mut cfg = Config::default();
    cfg.audio.latency_ms = LATENCY_MIN_MS;
    cfg.audio.gain_db = GAIN_MIN_DB;
    cfg.audio.limiter_ceiling_dbfs = Some(CEILING_MIN_DBFS);
    cfg.validate().unwrap();
    cfg.audio.latency_ms = LATENCY_MAX_MS;
    cfg.audio.gain_db = GAIN_MAX_DB;
    cfg.audio.limiter_ceiling_dbfs = Some(CEILING_MAX_DBFS);
    cfg.validate().unwrap();
    // Audio off needs no device.
    cfg.audio.source = AudioSource::Off;
    cfg.audio.pcm = String::new();
    cfg.validate().unwrap();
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
fn a_missing_file_is_the_defaults_and_a_bad_one_names_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("vdisplay.json");
    assert_eq!(Config::load(&missing), Ok(Config::default()));
    std::fs::write(&missing, r#"{"version": 1, "audio": {"gain_db": 12}}"#).unwrap();
    assert_eq!(Config::load(&missing).unwrap().audio.gain_db, 12.0);
    std::fs::write(&missing, r#"{"version": 2}"#).unwrap();
    let err = Config::load(&missing).unwrap_err();
    assert!(err.starts_with(&missing.display().to_string()), "{err}");
    assert!(err.contains("version 2"), "{err}");
    let err = Config::load(dir.path()).unwrap_err();
    assert!(err.starts_with("reading "), "{err}");
}

#[test]
fn each_part_of_the_config_reopens_only_its_own_side() {
    let base = Config::default();
    let mut video = base.clone();
    video.video.ndi_source = Some("STRIH-SNV (program)".into());
    let mut sound = base.clone();
    sound.audio.gain_db = 6.0;
    let mut picture = base.clone();
    picture.output.mode = "1920x1080@50".into();
    let flags = |new: &Config| {
        (
            base.reconnects(new),
            base.reconfigures_sound(new),
            base.reconfigures_picture(new),
        )
    };
    assert_eq!(flags(&base), (false, false, false));
    assert_eq!(flags(&video), (true, false, false));
    assert_eq!(flags(&sound), (false, true, false));
    assert_eq!(flags(&picture), (false, false, true));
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
        let mut cfg = Config::default();
        cfg.output.card = bad.into();
        assert!(
            cfg.validate().unwrap_err().starts_with("output.card"),
            "{bad}"
        );
    }
}
