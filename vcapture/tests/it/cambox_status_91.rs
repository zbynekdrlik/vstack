//! vstack#91: the capture program's rig-service status (`GET :8896/api/status`).

use camera_box::cambox_status::{
    judge, read_machine, render_route, render_status, Health, PATH, STATUS_GRACE_MS,
    WINDOW_STALE_MS,
};
use camera_box::cambox_video_http;
use camera_box::cambox_video_stats::{CounterSnapshot, NodeMeta};
use rig_service::PowerState;
use serde_json::Value;

const START: u64 = 1_795_142_950_000;
/// The snapshot's own read time, ms on the counters' monotonic clock (0 = their start).
const NOW: u64 = 120_000;

fn meta(jxs: Option<&str>) -> NodeMeta {
    NodeMeta {
        node: "cam2".into(),
        ndi_name: "CAM2 (usb)".into(),
        jxs_target: jxs.map(str::to_string),
        jxs_target_name: None,
        run_start_unix_ms: START,
        run_id: Some("b0a1:12345".into()),
        version: "1.9.4+g0123456789".into(),
    }
}

/// A healthy 1080p50 capture read at `NOW` whose newest window ended at `at`.
fn running(at: u64) -> CounterSnapshot {
    read_at(at, NOW)
}

/// The same, read at `now`.
fn read_at(at: u64, now: u64) -> CounterSnapshot {
    CounterSnapshot {
        now_mono_ms: now,
        window_mono_ms: Some(at),
        window_captured: Some(250),
        window_sent: Some(250),
        capture_frames: 5_000,
        emit_frames: 5_000,
        capture_width: Some(1920),
        capture_height: Some(1080),
        capture_fps_milli: Some(50_000),
        window_fps_milli: Some(49_990),
        window_luma_p99: Some(200),
        window_at_ms: Some(START + at),
        ..CounterSnapshot::default()
    }
}

#[test]
fn a_running_capture_is_ok() {
    assert_eq!(
        judge(&meta(None), &running(NOW - 2_000)),
        (Health::Ok, vec![])
    );
}

#[test]
fn no_window_is_warn_inside_the_grace_and_bad_after_it() {
    let at = |now| CounterSnapshot {
        now_mono_ms: now,
        ..CounterSnapshot::default()
    };
    let (h, p) = judge(&meta(None), &at(STATUS_GRACE_MS));
    assert_eq!(h, Health::Warn, "{p:?}");
    let (h, p) = judge(&meta(None), &at(STATUS_GRACE_MS + 1));
    assert_eq!(h, Health::Bad, "{p:?}");
    assert_eq!(p.len(), 1, "{p:?}");
}

#[test]
fn a_window_older_than_the_limit_is_a_stopped_capture() {
    let (h, _) = judge(&meta(None), &running(NOW - WINDOW_STALE_MS));
    assert_eq!(h, Health::Ok);
    let (h, p) = judge(&meta(None), &running(NOW - WINDOW_STALE_MS - 1));
    assert_eq!(h, Health::Bad);
    assert!(p[0].contains("capture"), "{p:?}");
}

#[test]
fn a_black_picture_is_bad() {
    let mut s = running(NOW);
    s.window_luma_p99 = Some(23);
    let (h, p) = judge(&meta(None), &s);
    assert_eq!(h, Health::Bad);
    assert!(p[0].contains("black"), "{p:?}");
    s.window_luma_p99 = Some(24);
    assert_eq!(judge(&meta(None), &s).0, Health::Ok);
}

#[test]
fn a_slow_capture_warns_and_a_far_slower_one_is_bad() {
    let at = |fps_milli| {
        let mut s = running(NOW);
        s.window_fps_milli = Some(fps_milli);
        judge(&meta(None), &s).0
    };
    assert_eq!(at(47_500), Health::Ok); // 95 %: a slow source clock is not a fault
    assert_eq!(at(47_499), Health::Warn);
    assert_eq!(at(25_000), Health::Warn);
    assert_eq!(at(24_999), Health::Bad);
    assert_eq!(at(0), Health::Bad);
}

/// vstack#190: a camera at 50 is captured without a fault, at the 50 that its card negotiated.
#[test]
fn a_camera_at_a_rate_the_rig_cannot_use_is_bad() {
    let c = camera_box::cambox_video_stats::CamboxVideoCounters::default();
    let seen = |wrong| {
        c.note_camera_rate(wrong);
        CounterSnapshot {
            camera_rate_wrong: c.snapshot().camera_rate_wrong,
            ..running(NOW)
        }
    };
    assert_eq!(judge(&meta(None), &seen(false)), (Health::Ok, vec![]));
    let mut at_50 = seen(true);
    let (h, p) = judge(&meta(None), &at_50);
    assert_eq!(h, Health::Bad);
    assert_eq!(p, [camera_box::camera_rate::sentence(49.99)]);
    // it stands beside the capture's own check
    at_50.window_fps_milli = Some(40_000);
    let (h, p) = judge(&meta(None), &at_50);
    assert_eq!((h, p.len()), (Health::Bad, 2), "{p:?}");
    assert_eq!(judge(&meta(None), &seen(false)).0, Health::Ok);
}

#[test]
fn frames_captured_but_none_sent_to_ndi_is_bad() {
    let mut s = running(NOW);
    s.window_sent = Some(0);
    let (h, p) = judge(&meta(None), &s);
    assert_eq!(h, Health::Bad);
    assert!(p[0].contains("NDI"), "{p:?}");
}

/// vstack#173: an output that is off on purpose is no fault, and the status says that it is.
#[test]
fn an_ndi_output_that_is_off_is_no_fault() {
    let status = |target, off| {
        let s = CounterSnapshot {
            ndi_off: off,
            window_sent: None,
            jxs_connected_at_ms: Some(START),
            jxs_window_mono_ms: Some(NOW - 2_000),
            jxs_window_frames: Some(150),
            ..running(NOW - 2_000)
        };
        render_status(&meta(target), &s, (None, None), PowerState::On)
    };
    let off = status(Some("strih:7002"), true);
    assert_eq!(off["health"], "ok", "{off}");
    assert_eq!(off["ndi_output"], false);
    assert_eq!(status(Some("strih:7002"), false)["ndi_output"], true);
    // but then the picture goes somewhere
    let nowhere = status(None, true);
    assert_eq!(nowhere["health"], "warn");
    assert!(
        nowhere["problems"][0].as_str().unwrap().contains("nowhere"),
        "{nowhere}"
    );
    assert_eq!(status(None, false)["health"], "ok");
}

/// vstack#173: nor is a window in which it was off for a part, and what it sent then still counts.
#[test]
fn a_window_with_the_ndi_output_off_judges_nothing() {
    use camera_box::cambox_video_stats::{render_json, CamboxVideoCounters, CaptureWindow};
    let c = CamboxVideoCounters::default();
    let window = |ndi_sent, ndi_off| CaptureWindow {
        captured: 298,
        sent: 300,
        starvation_repeats: 2,
        blind_shed: 1,
        ndi_sent,
        ndi_off,
        ..CaptureWindow::default()
    };
    c.note_capture_window(&window(Some(0), false));
    assert_eq!(c.snapshot().window_sent, Some(0));
    c.note_capture_window(&window(Some(120), true));
    // the burn thread's, which has no counts of its own
    c.note_capture_window(&window(None, true));
    let s = c.snapshot();
    assert_eq!((s.window_captured, s.window_sent), (Some(298), None));
    assert_eq!((s.ndi_sent, s.emit_frames), (120, 900));
    // what NDI repeats and leaves out counts only while it is on, the capture's own loss always
    assert_eq!((s.ndi_duplicated, s.ndi_skipped, s.capture_lost), (2, 1, 6));
    let kinds = |ndi_off| {
        let s = CounterSnapshot {
            ndi_off,
            ..s.clone()
        };
        let doc = render_json(&meta(Some("strih:7002")), &s, START);
        let all = doc["connections"].as_array().unwrap().iter();
        all.map(|c| c["kind"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds(false), ["ndi", "jxs"]);
    assert_eq!(kinds(true), ["jxs"], "no output, no connection");
}

#[test]
fn a_jpeg_xs_link_that_is_not_up_warns_after_the_grace() {
    let m = meta(Some("10.77.9.80:6000"));
    let (h, p) = judge(&m, &running(NOW));
    assert_eq!(h, Health::Warn);
    assert!(p[0].contains("10.77.9.80:6000"), "{p:?}");
    assert_eq!(judge(&m, &read_at(4_000, 5_000)).0, Health::Ok);
    let mut up = running(NOW);
    up.jxs_connected_at_ms = Some(START + 1_000);
    (up.jxs_window_mono_ms, up.jxs_window_frames) = (Some(NOW - 3_000), Some(150));
    assert_eq!(judge(&m, &up), (Health::Ok, vec![]));
}

#[test]
fn every_problem_is_listed_and_the_worst_sets_the_health() {
    let mut s = running(NOW);
    s.window_fps_milli = Some(40_000);
    s.window_luma_p99 = Some(0);
    let (h, p) = judge(&meta(Some("10.77.9.80:6000")), &s);
    assert_eq!(h, Health::Bad);
    assert_eq!(p.len(), 3, "{p:?}");
}

#[test]
fn the_status_carries_the_contract_fields() {
    let machine =
        rig_service::machine_from_json(r#"{"name": "cam2", "addresses": ["10.77.9.62"]}"#).unwrap();
    let v = render_status(
        &meta(None),
        &running(NOW),
        (Some(machine), None),
        PowerState::On,
    );
    assert_eq!(v["app"], "vcapture");
    assert_eq!(v["version"], "1.9.4+g0123456789");
    assert_eq!(v["run_id"], "b0a1:12345");
    assert_eq!(v["health"], "ok");
    assert_eq!(v["problems"], Value::Array(vec![]));
    assert_eq!(v["contract"], 2);
    assert_eq!(v["machine"]["name"], "cam2");
    assert_eq!(v["machine"]["addresses"][0], "10.77.9.62");
    assert_eq!(v["machine_error"], Value::Null);
    assert_eq!(v["state"], "on");
    assert_eq!(v["switchable"], true);
}

#[test]
fn an_unreadable_machine_file_warns_and_a_missing_one_does_not() {
    let v = render_status(&meta(None), &running(NOW), (None, None), PowerState::On);
    assert_eq!(
        (v["health"].as_str(), v["machine"].is_null()),
        (Some("ok"), true)
    );
    let v = render_status(
        &meta(None),
        &running(NOW),
        (None, Some("bad json".into())),
        PowerState::On,
    );
    assert_eq!(v["health"], "warn");
    assert_eq!(v["machine_error"], "bad json");
    assert!(
        v["problems"][0].as_str().unwrap().contains("bad json"),
        "{v}"
    );
}

#[test]
fn the_machine_file_is_read_missing_or_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("machine.json");
    assert_eq!(read_machine(&f), (None, None));
    std::fs::write(
        &f,
        r#"{"name": "cam2", "venue": "pp", "addresses": ["10.77.9.62"]}"#,
    )
    .unwrap();
    let (m, e) = read_machine(&f);
    assert_eq!((m.unwrap().name, e), ("cam2".to_string(), None));
    std::fs::write(&f, "{").unwrap();
    let (m, e) = read_machine(&f);
    assert!(m.is_none() && e.is_some());
}

#[test]
fn the_server_answers_the_status_beside_the_counters() {
    let f = std::path::Path::new("/nonexistent/vstack91/machine.json");
    let s = running(NOW);
    let status = render_route(
        PATH,
        &meta(None),
        &s,
        START + NOW,
        f,
        None,
        (PowerState::On, None),
    )
    .expect("status");
    let v: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(
        (v["app"].as_str(), v["health"].as_str()),
        (Some("vcapture"), Some("ok"))
    );
    let video = render_route(
        "/video.json",
        &meta(None),
        &s,
        START + NOW,
        f,
        None,
        (PowerState::On, None),
    )
    .expect("video");
    assert_eq!(
        serde_json::from_str::<Value>(&video).unwrap()["kind"],
        "cambox"
    );
    assert_eq!(
        render_route(
            "/nope",
            &meta(None),
            &s,
            START + NOW,
            f,
            None,
            (PowerState::On, None)
        ),
        None
    );
    let (r, _) = cambox_video_http::route(Some("GET /api/status HTTP/1.1\r\n\r\n"), |p| {
        render_route(
            p,
            &meta(None),
            &s,
            START + NOW,
            f,
            None,
            (PowerState::On, None),
        )
    });
    assert_eq!(r.status, 200);
}

#[test]
fn nothing_captured_yet_is_not_an_ndi_fault() {
    let mut s = running(NOW);
    (s.window_captured, s.window_sent, s.window_fps_milli) = (Some(0), Some(0), None);
    assert_eq!(judge(&meta(None), &s), (Health::Ok, vec![]));
}

#[test]
fn the_jpeg_xs_link_has_the_whole_grace_to_come_up() {
    let m = meta(Some("10.77.9.80:6000"));
    let edge = STATUS_GRACE_MS;
    assert_eq!(judge(&m, &read_at(edge - 1_000, edge)).0, Health::Ok);
    assert_eq!(judge(&m, &read_at(edge, edge + 1)).0, Health::Warn);
}

#[test]
fn a_machine_file_that_cannot_be_read_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let (m, e) = read_machine(dir.path()); // a directory: EISDIR, not "missing"
    assert!(m.is_none() && e.is_some(), "{e:?}");
}

#[test]
fn the_server_starts_on_a_free_port_and_reports_a_taken_one() {
    let taken = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    assert!(!cambox_video_http::spawn_routes(port, |_| None));
    assert!(!cambox_video_http::spawn(port, || "x".into()));
    drop(taken);
    let free = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    assert!(cambox_video_http::spawn(port, || "{\"v\":1}".into()));
    let get = |path: &str| {
        use std::io::{Read, Write};
        let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(c, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        out
    };
    let video = get("/video.json");
    assert!(
        video.starts_with("HTTP/1.1 200") && video.ends_with("{\"v\":1}"),
        "{video}"
    );
    assert!(get(PATH).starts_with("HTTP/1.1 404"));
}

#[test]
fn start_from_env_is_off_at_port_zero_and_serves_the_status_otherwise() {
    use camera_box::cambox_video_stats::{CamboxVideoCounters, PORT_ENV};
    let counters = std::sync::Arc::new(CamboxVideoCounters::default());
    // this process's only env writer: nextest gives each test a process of its own
    std::env::set_var(PORT_ENV, "0");
    let dir = tempfile::tempdir().unwrap();
    let config = || {
        use camera_box::{camera_config::CameraConfig, config_api, jxs_switch};
        let file = dir.path().join("config.json");
        let own = CameraConfig::from_box(
            Ok(Some("strih.lan:7002".into())),
            Some("strih-snv"),
            0,
            8,
            2,
        );
        let running = config_api::Running::load(&file, own);
        let (switch, _feed) = jxs_switch::start(&running.config.jxs, Box::new(|_| None)).unwrap();
        std::sync::Arc::new(config_api::ConfigApi::new(
            running,
            file,
            Some(switch),
            counters.clone(),
        ))
    };
    let state = dir.path().join("state.json");
    std::fs::write(&state, r#"{"state":"off"}"#).unwrap();
    let power = std::sync::Arc::new(camera_box::capture_power::PowerApi::load(
        state,
        counters.clone(),
    ));
    assert!(!cambox_video_http::start_from_env(
        meta(None),
        counters.clone(),
        config(),
        power.clone()
    ));
    let free = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    std::env::set_var(PORT_ENV, port.to_string());
    let config = config();
    config.ndi_library().open(|_| Ok::<_, String>(())).unwrap();
    let load = |_| Ok::<_, String>(());
    config.monitor_library().for_search(load);
    let settings = std::sync::Arc::clone(&config);
    assert!(cambox_video_http::start_from_env(
        meta(None),
        counters.clone(),
        config,
        power.clone()
    ));
    use std::io::{Read, Write};
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(c, "GET {PATH} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).unwrap();
    assert!(
        out.starts_with("HTTP/1.1 200") && out.contains("\"app\":\"vcapture\""),
        "{out}"
    );
    // vstack#134: the saved off shows, and a PUT reads the new state back
    assert!(out.contains("\"state\":\"off\""), "{out}");
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let body = r#"{"state":"on"}"#;
    write!(
        c,
        "PUT /api/state HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).unwrap();
    assert!(
        out.starts_with("HTTP/1.1 202 Accepted\r\n")
            && out.contains("\"app\":\"vcapture\"")
            && out.contains("\"state\":\"on\""),
        "{out}"
    );
    // vstack#126: the link and its source come from the config
    assert!(out.contains("\"config_source\":\"drop-in\""), "{out}");
    assert!(out.contains("\"to\":\"strih-snv\""), "{out}");
    // vstack#154: and the library that sends the NDI and receives it
    assert!(out.contains("\"ndi_library\":\"nstack\""), "{out}");
    assert!(out.contains("\"ndi_monitor_library\":\"nstack\""), "{out}");
    // vstack#173: and whether it sends any
    assert!(out.contains("\"ndi_output\":true"), "{out}");
    let mut off = settings.running().config;
    off.ndi.output = false;
    let put = cambox_video_http::Request {
        method: "PUT".into(),
        path: camera_box::config_api::PATH.into(),
        if_match: None,
        body: off.to_json(),
        who: "test".into(),
    };
    assert_eq!(settings.answer(&put).unwrap().status, 200);
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(c, "GET {PATH} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).unwrap();
    assert!(out.contains("\"ndi_output\":false"), "{out}");
    // vstack#154: an off by hand forgets what was refused, so the next on tries the library again.
    // The camera above still waits for its on, so this is another one, and it runs
    let on = std::sync::Arc::new(camera_box::capture_power::PowerApi::load(
        dir.path().join("on.json"),
        counters.clone(),
    ));
    let switch = std::sync::Arc::clone(on.switch());
    std::thread::spawn(move || {
        switch.follow(
            |running| {
                while running.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Ok::<_, String>(())
            },
            |_| (),
        )
    });
    while !on.switch().settled() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let free = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    std::env::set_var(PORT_ENV, port.to_string());
    let config = std::sync::Arc::clone(&settings);
    assert!(cambox_video_http::start_from_env(
        meta(None),
        counters,
        config,
        on
    ));
    config_refuses(&settings);
    let on_by_hand = ("on", 202, true);
    for (state, code, refused) in [("neither", 400, true), on_by_hand, ("off", 202, false)] {
        let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let body = format!(r#"{{"state":"{state}"}}"#);
        write!(
            c,
            "PUT /api/state HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        assert!(out.starts_with(&format!("HTTP/1.1 {code} ")), "{out}");
        assert_eq!(settings.ndi_library().problem().is_some(), refused);
        assert_eq!(settings.monitor_library().problem().is_some(), refused);
    }
}

/// Neither end of `config` can use its library.
fn config_refuses(config: &camera_box::config_api::ConfigApi) {
    // what was in use goes with the capture side
    config.detach();
    let fails = |_| Err::<(), _>("no file");
    assert!(config.ndi_library().open(fails).is_err());
    config.monitor_library().for_search(fails);
}

#[test]
fn ndi_that_stops_after_a_good_hour_is_bad() {
    // the totals of a good hour must not hide a newest window with nothing sent
    let mut s = running(NOW);
    s.emit_frames = 180_000;
    s.window_sent = Some(0);
    assert_eq!(judge(&meta(None), &s).0, Health::Bad);
}

#[test]
fn a_jpeg_xs_link_that_stops_or_sends_nothing_after_connecting_warns() {
    let m = meta(Some("10.77.9.80:6000"));
    let mut s = running(NOW);
    s.jxs_connected_at_ms = Some(START + 1_000);
    (s.jxs_window_mono_ms, s.jxs_window_frames) = (Some(NOW - WINDOW_STALE_MS), Some(150));
    assert_eq!(judge(&m, &s).0, Health::Ok);
    s.jxs_window_mono_ms = Some(NOW - WINDOW_STALE_MS - 1);
    let (h, p) = judge(&m, &s);
    assert_eq!(h, Health::Warn);
    assert!(p[0].contains("stopped"), "{p:?}");
    (s.jxs_window_mono_ms, s.jxs_window_frames) = (Some(NOW), Some(0));
    let (h, p) = judge(&m, &s);
    assert_eq!(h, Health::Warn);
    assert!(p[0].contains("sent no frame"), "{p:?}");
    // connected, no window read yet: fine inside the grace, a warning after it
    let mut early = read_at(4_000, 5_000);
    early.jxs_connected_at_ms = Some(START + 1_000);
    assert_eq!(judge(&m, &early).0, Health::Ok);
    (s.jxs_window_mono_ms, s.jxs_window_frames) = (None, None);
    let (h, p) = judge(&m, &s);
    assert_eq!(h, Health::Warn);
    assert!(p[0].contains("no window"), "{p:?}");
}

#[test]
fn a_wall_clock_step_does_not_move_the_verdict() {
    // the unix stamps jump an hour back; the monotonic ones the judge reads do not
    let mut s = running(NOW - 2_000);
    s.window_at_ms = Some(START - 3_600_000);
    assert_eq!(judge(&meta(None), &s), (Health::Ok, vec![]));
}

#[test]
fn a_capture_without_a_negotiated_rate_is_judged_by_its_own_window() {
    let mut s = running(NOW);
    (s.capture_fps_milli, s.window_fps_milli) = (None, Some(200));
    let (h, p) = judge(&meta(None), &s);
    assert_eq!(h, Health::Warn);
    assert!(p[0].contains("no negotiated rate"), "{p:?}");
}

#[test]
fn the_counters_keep_the_newest_windows_on_their_own_clock() {
    use camera_box::cambox_video_stats::{CamboxVideoCounters, CaptureWindow, InputWindow};
    let c = CamboxVideoCounters::default();
    let s = c.snapshot();
    assert_eq!(
        (s.window_mono_ms, s.window_sent, s.jxs_window_mono_ms),
        (None, None, None)
    );
    c.note_capture_window(&CaptureWindow {
        captured: 250,
        sent: 249,
        capture_dropped_total: 0,
        corrupted_total: 0,
        starvation_repeats: 0,
        blind_shed: 0,
        ndi_sent: None,
        ndi_dropped: 0,
        ndi_off: false,
    });
    c.note_capture_input(&InputWindow {
        fps: 50.0,
        luma_p99: Some(200),
        at_unix_ms: 1,
    });
    let s = c.snapshot();
    assert_eq!((s.window_captured, s.window_sent), (Some(250), Some(249)));
    let at = s.window_mono_ms.expect("noted");
    assert!(at <= s.now_mono_ms && s.now_mono_ms < 60_000, "{s:?}");
    c.note_jxs_window(
        1,
        &camera_box::cambox_video_stats::JxsWindow {
            frames: 150,
            ..Default::default()
        },
    );
    let s = c.snapshot();
    assert_eq!(s.jxs_window_frames, Some(150));
    assert!(s.jxs_window_mono_ms.expect("noted") <= s.now_mono_ms);
}

#[test]
fn a_zero_negotiated_rate_counts_as_none() {
    let mut s = running(NOW);
    s.capture_fps_milli = Some(0);
    let (h, p) = judge(&meta(None), &s);
    assert_eq!(h, Health::Warn);
    assert!(p[0].contains("no negotiated rate"), "{p:?}");
}

#[test]
fn a_connected_jpeg_xs_link_has_the_whole_grace_to_report_a_window() {
    let m = meta(Some("10.77.9.80:6000"));
    let at = |now| {
        let mut s = read_at(now - 1_000, now);
        s.jxs_connected_at_ms = Some(START + 1_000);
        judge(&m, &s).0
    };
    assert_eq!(at(STATUS_GRACE_MS), Health::Ok);
    assert_eq!(at(STATUS_GRACE_MS + 1), Health::Warn);
}

#[test]
fn the_counters_clock_runs() {
    let c = camera_box::cambox_video_stats::CamboxVideoCounters::default();
    let first = c.snapshot().now_mono_ms;
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(c.snapshot().now_mono_ms >= first + 20);
}

#[test]
fn a_slow_start_or_ndi_warming_up_only_warns_inside_the_grace() {
    // the first window's clock starts before the device streams, and NDI may not have sent yet
    let mut s = read_at(5_000, 6_000);
    s.window_fps_milli = Some(20_000);
    s.window_sent = Some(0);
    let (h, p) = judge(&meta(None), &s);
    assert_eq!(h, Health::Warn, "{p:?}");
    assert_eq!(p.len(), 2, "{p:?}");
    let mut s = read_at(STATUS_GRACE_MS, STATUS_GRACE_MS + 1);
    s.window_fps_milli = Some(20_000);
    assert_eq!(judge(&meta(None), &s).0, Health::Bad);
}

// vstack#98: the JPEG XS link this node sends, as the contract's `links` entry (v2 §1.6).

use camera_box::cambox_video_stats::JxsQuality;

/// A clean 5-s window: 6 bpp automatic, 30 fps, reports read, nothing lost, no cap.
fn clean() -> JxsQuality {
    JxsQuality {
        bpp: 6,
        fps_milli: Some(30_000),
        lost: Some(0),
        auto: true,
        cap: 0,
        stepped_down: None,
        dropped: 0,
        late: 0,
        window_ms: 5_000,
    }
}

/// A link up since the start whose newest window, `q`, ended at `NOW - 2000`.
fn linked_with(q: JxsQuality) -> CounterSnapshot {
    let mut s = running(NOW - 2_000);
    s.jxs_connected_at_ms = Some(START + 1_000);
    s.jxs_window_mono_ms = Some(NOW - 2_000);
    s.jxs_window_frames = Some(150);
    s.jxs_bpp = Some(u64::from(q.bpp));
    s.jxs_quality = Some(q);
    s
}

fn m() -> NodeMeta {
    NodeMeta {
        jxs_target_name: Some("strih-snv".into()),
        ..meta(Some("10.77.9.22:7002"))
    }
}

fn link(s: &CounterSnapshot) -> Value {
    camera_box::cambox_status::jxs_link(&m(), s).expect("a link")
}

fn problems(l: &Value) -> Vec<String> {
    l["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_clean_automatic_link_is_ok_and_says_its_quality() {
    let l = link(&linked_with(clean()));
    assert_eq!(l["id"], "jxs");
    assert_eq!(l["to"], "strih-snv", "the receiving machine's rig name");
    assert_eq!(l["kind"], "jpeg-xs");
    assert_eq!(l["direction"], "up");
    assert_eq!(l["health"], "ok", "{l}");
    assert!(problems(&l).is_empty());
    assert_eq!(l["detail"], "6 bpp (auto) · 30.0 fps · lost 0/5 s");
}

#[test]
fn a_cap_holding_an_automatic_link_warns_and_a_cap_above_it_does_not() {
    let s = linked_with(JxsQuality {
        bpp: 4,
        cap: 4,
        ..clean()
    });
    let l = link(&s);
    assert_eq!(
        (l["health"].as_str(), l["detail"].as_str()),
        (Some("warn"), Some("4 bpp (cap 4) · 30.0 fps · lost 0/5 s"))
    );
    assert_eq!(problems(&l), ["the receiver caps the link at 4 bpp"]);
    assert_eq!(judge(&m(), &s).0, Health::Ok, "quality stays on the link");
    // a cap above the bpp limits nothing
    let l = link(&linked_with(JxsQuality { cap: 8, ..clean() }));
    assert_eq!(
        (l["health"].as_str(), l["detail"].as_str()),
        (Some("ok"), Some("6 bpp (auto) · 30.0 fps · lost 0/5 s"))
    );
    // a fixed sender above the receiver's cap ignores it: named, never shown as a cap
    let l = link(&linked_with(JxsQuality {
        auto: false,
        cap: 4,
        ..clean()
    }));
    assert_eq!(l["health"], "warn");
    assert!(
        l["detail"].as_str().unwrap().starts_with("6 bpp (fixed)"),
        "{l}"
    );
    assert_eq!(
        problems(&l),
        ["the receiver asks for at most 4 bpp, the fixed sender sends 6"]
    );
}

#[test]
fn a_reported_loss_or_a_dropped_frame_warns_and_the_node_stays_ok() {
    let s = linked_with(JxsQuality {
        lost: Some(3),
        ..clean()
    });
    let l = link(&s);
    assert_eq!(l["health"], "warn");
    assert_eq!(
        problems(&l),
        ["the receiver lost 3 slices in the last window"]
    );
    assert!(l["detail"].as_str().unwrap().ends_with("lost 3/5 s"), "{l}");
    assert_eq!(judge(&m(), &s).0, Health::Ok);
    // a frame the sender itself dropped never reached the receiver, so no report names it
    let s = linked_with(JxsQuality {
        dropped: 2,
        ..clean()
    });
    let l = link(&s);
    assert_eq!(l["health"], "warn");
    assert_eq!(
        problems(&l),
        ["the sender dropped 2 frames in the last window"]
    );
    assert_eq!(judge(&m(), &s).0, Health::Ok);
}

/// vstack#112: frames the receiver decoded late in the window warn, and only there: the step
/// down they cause may last for hours after the last of them.
#[test]
fn late_frames_in_the_window_warn_and_the_step_down_after_them_does_not() {
    let late = JxsQuality {
        bpp: 5,
        stepped_down: Some("receiver-late"),
        late: 4,
        ..clean()
    };
    let l = link(&linked_with(late));
    assert_eq!(l["health"], "warn");
    assert_eq!(
        problems(&l),
        ["the receiver decoded 4 frames late in the last window"]
    );
    let l = link(&linked_with(JxsQuality { late: 0, ..late }));
    assert_eq!(l["health"], "ok", "{l}");
    assert_eq!(
        l["detail"],
        "5 bpp (auto, receiver-late) · 30.0 fps · lost 0/5 s"
    );
}

/// vstack#112 (owner 18.12.2026, vstack#98): a step down under load is fine while nothing is
/// lost. The detail says why the bpp is low.
#[test]
fn a_step_down_that_loses_nothing_is_ok_and_named_in_the_detail() {
    let stepped = JxsQuality {
        bpp: 4,
        stepped_down: Some("encode-slow"),
        ..clean()
    };
    let l = link(&linked_with(stepped));
    assert_eq!(l["health"], "ok", "{l}");
    assert!(problems(&l).is_empty(), "{l}");
    assert_eq!(
        l["detail"],
        "4 bpp (auto, encode-slow) · 30.0 fps · lost 0/5 s"
    );
    let l = link(&linked_with(JxsQuality {
        lost: Some(3),
        ..stepped
    }));
    assert_eq!(l["health"], "warn");
    assert_eq!(
        problems(&l),
        ["the receiver lost 3 slices in the last window"]
    );
    // a step down to the receiver's cap is named once, as the cap
    let l = link(&linked_with(JxsQuality {
        bpp: 4,
        cap: 4,
        stepped_down: Some("receiver-cap"),
        ..clean()
    }));
    assert_eq!(problems(&l), ["the receiver caps the link at 4 bpp"]);
    assert_eq!(l["detail"], "4 bpp (cap 4) · 30.0 fps · lost 0/5 s");
    // the cap is gone and the bpp has not climbed yet: nothing holds the link down any more
    let l = link(&linked_with(JxsQuality {
        bpp: 4,
        stepped_down: Some("receiver-cap"),
        ..clean()
    }));
    assert_eq!(
        (l["health"].as_str(), l["detail"].as_str()),
        (
            Some("ok"),
            Some("4 bpp (auto, receiver-cap) · 30.0 fps · lost 0/5 s")
        )
    );
}

#[test]
fn a_window_without_a_report_claims_no_loss_and_no_cap() {
    let l = link(&linked_with(JxsQuality {
        lost: None,
        ..clean()
    }));
    assert_eq!(l["health"], "ok");
    assert_eq!(l["detail"], "6 bpp (auto) · 30.0 fps · lost -/5 s");
    // a longer window says its own length; a window of no length has no rate
    let l = link(&linked_with(JxsQuality {
        fps_milli: None,
        window_ms: 7_400,
        ..clean()
    }));
    assert_eq!(l["detail"], "6 bpp (auto) · - fps · lost 0/7 s");
}

#[test]
fn a_link_with_no_picture_is_bad_and_claims_no_quality() {
    let mut s = linked_with(JxsQuality {
        lost: Some(12),
        cap: 4,
        bpp: 4,
        ..clean()
    });
    s.jxs_window_mono_ms = Some(NOW - WINDOW_STALE_MS - 1);
    let l = link(&s);
    assert_eq!(l["health"], "bad", "stopped");
    assert_eq!(l["detail"], "no picture · last 4 bpp");
    assert_eq!(problems(&l).len(), 1, "only why it carries nothing: {l}");
    let mut s = linked_with(clean());
    s.jxs_window_frames = Some(0);
    assert_eq!(link(&s)["health"], "bad", "a window of no frame");
    // starting: connected inside the grace, no window yet
    let mut s = read_at(1_000, 5_000);
    s.jxs_connected_at_ms = Some(START + 1_000);
    let l = link(&s);
    assert_eq!(l["health"], "warn", "{l}");
    assert!(problems(&l)[0].contains("starting"), "{l}");
    assert_eq!(l["detail"], "no window yet");
    // not up after the grace
    let s = read_at(NOW - 2_000, NOW);
    let l = link(&s);
    assert_eq!(
        (l["health"].as_str(), l["detail"].as_str()),
        (Some("bad"), Some("no picture"))
    );
}

#[test]
fn the_status_carries_its_links_and_names_vcapture() {
    let v = render_status(&m(), &linked_with(clean()), (None, None), PowerState::On);
    assert_eq!(v["app"], "vcapture");
    assert_eq!(v["links"].as_array().map(Vec::len), Some(1));
    assert_eq!(v["links"][0]["to"], "strih-snv");
    let v = render_status(&meta(None), &running(NOW), (None, None), PowerState::On);
    assert_eq!(v["links"], serde_json::json!([]), "no link, no entry");
}

#[test]
fn a_send_window_publishes_its_quality_whole() {
    use camera_box::cambox_video_stats::{CamboxVideoCounters, JxsWindow};
    let c = CamboxVideoCounters::default();
    assert_eq!(c.snapshot().jxs_quality, None);
    let mut sw = camera_box::jxs_link::SendWindow {
        frames: 150,
        window_s: 5.0,
        bpp: 4,
        auto: true,
        reports: 5,
        rx_slices_lost: 7,
        rx_bpp_cap: 4,
        dropped_busy: 2,
        rx_late_frames: 9,
        encode_errors: 1,
        bpp_reason: Some(camera_box::jxs_auto_bpp::StepReason::ReceiverCap),
        ..Default::default()
    };
    c.note_jxs_window(1, &JxsWindow::from_send_window(&sw));
    assert_eq!(
        c.snapshot().jxs_quality,
        Some(JxsQuality {
            bpp: 4,
            fps_milli: Some(30_000),
            lost: Some(7),
            auto: true,
            cap: 4,
            stepped_down: Some("receiver-cap"),
            dropped: 3,
            late: 9,
            window_ms: 5_000,
        })
    );
    // a step up clears the step down; no report: neither loss nor cap; no length: no rate
    sw.bpp_reason = Some(camera_box::jxs_auto_bpp::StepReason::Clean { needed_s: 10 });
    sw.window_s = 0.0;
    sw.auto = false;
    sw.reports = 0;
    c.note_jxs_window(2, &JxsWindow::from_send_window(&sw));
    let q = c.snapshot().jxs_quality.expect("published");
    assert_eq!(
        (q.fps_milli, q.auto, q.stepped_down, q.lost, q.cap),
        (None, false, None, None, 0)
    );
}

/// dcontroller matches `to` by name only: without the receiver's rig name the link names the
/// target's host and says the name is missing.
#[test]
fn a_link_without_the_receivers_name_says_so() {
    let s = linked_with(clean());
    let l =
        camera_box::cambox_status::jxs_link(&meta(Some("10.77.9.22:7002")), &s).expect("a link");
    assert_eq!(
        (l["to"].as_str(), l["health"].as_str()),
        (Some("10.77.9.22"), Some("warn"))
    );
    assert_eq!(
        problems(&l),
        ["the receiving machine's name is not set (jxs.name in /api/config)"]
    );
}
