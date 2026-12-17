//! vstack#91: the capture program's rig-service status (`GET :8896/api/status`).

use camera_box::cambox_status::{
    judge, read_machine, render_route, render_status, Health, PATH, STATUS_GRACE_MS,
    WINDOW_STALE_MS,
};
use camera_box::cambox_video_http;
use camera_box::cambox_video_stats::{CounterSnapshot, NodeMeta};
use serde_json::Value;

const START: u64 = 1_795_142_950_000;

fn meta(jxs: Option<&str>) -> NodeMeta {
    NodeMeta {
        node: "cam2".into(),
        ndi_name: "CAM2 (usb)".into(),
        jxs_target: jxs.map(str::to_string),
        run_start_unix_ms: START,
        run_id: Some("b0a1:12345".into()),
        version: "1.9.4+g0123456789".into(),
    }
}

/// A healthy 1080p50 capture whose newest window ended at `at`.
fn running(at: u64) -> CounterSnapshot {
    CounterSnapshot {
        capture_frames: 5_000,
        emit_frames: 5_000,
        capture_width: Some(1920),
        capture_height: Some(1080),
        capture_fps_milli: Some(50_000),
        window_fps_milli: Some(49_990),
        window_luma_p99: Some(200),
        window_at_ms: Some(at),
        ..CounterSnapshot::default()
    }
}

const NOW: u64 = START + 120_000;

#[test]
fn a_running_capture_is_ok() {
    assert_eq!(
        judge(&meta(None), &running(NOW - 2_000), NOW),
        (Health::Ok, vec![])
    );
}

#[test]
fn no_window_is_warn_inside_the_grace_and_bad_after_it() {
    let none = CounterSnapshot::default();
    let (h, p) = judge(&meta(None), &none, START + STATUS_GRACE_MS - 1);
    assert_eq!(h, Health::Warn, "{p:?}");
    let (h, p) = judge(&meta(None), &none, START + STATUS_GRACE_MS + 1);
    assert_eq!(h, Health::Bad, "{p:?}");
    assert_eq!(p.len(), 1, "{p:?}");
}

#[test]
fn a_window_older_than_the_limit_is_a_stopped_capture() {
    let (h, _) = judge(&meta(None), &running(NOW - WINDOW_STALE_MS), NOW);
    assert_eq!(h, Health::Ok);
    let (h, p) = judge(&meta(None), &running(NOW - WINDOW_STALE_MS - 1), NOW);
    assert_eq!(h, Health::Bad);
    assert!(p[0].contains("capture"), "{p:?}");
}

#[test]
fn a_black_picture_is_bad() {
    let mut s = running(NOW);
    s.window_luma_p99 = Some(23);
    let (h, p) = judge(&meta(None), &s, NOW);
    assert_eq!(h, Health::Bad);
    assert!(p[0].contains("black"), "{p:?}");
    s.window_luma_p99 = Some(24);
    assert_eq!(judge(&meta(None), &s, NOW).0, Health::Ok);
}

#[test]
fn a_slow_capture_warns_and_a_far_slower_one_is_bad() {
    let at = |fps_milli| {
        let mut s = running(NOW);
        s.window_fps_milli = Some(fps_milli);
        judge(&meta(None), &s, NOW).0
    };
    assert_eq!(at(47_500), Health::Ok); // 95 %: a slow source clock is not a fault
    assert_eq!(at(47_499), Health::Warn);
    assert_eq!(at(25_000), Health::Warn);
    assert_eq!(at(24_999), Health::Bad);
    assert_eq!(at(0), Health::Bad);
}

#[test]
fn frames_captured_but_none_sent_to_ndi_is_bad() {
    let mut s = running(NOW);
    s.emit_frames = 0;
    let (h, p) = judge(&meta(None), &s, NOW);
    assert_eq!(h, Health::Bad);
    assert!(p[0].contains("NDI"), "{p:?}");
}

#[test]
fn a_jpeg_xs_link_that_is_not_up_warns_after_the_grace() {
    let m = meta(Some("10.77.9.80:6000"));
    let (h, p) = judge(&m, &running(NOW), NOW);
    assert_eq!(h, Health::Warn);
    assert!(p[0].contains("10.77.9.80:6000"), "{p:?}");
    let early = START + 5_000;
    assert_eq!(judge(&m, &running(early), early).0, Health::Ok);
    let mut up = running(NOW);
    up.jxs_connected_at_ms = Some(START + 1_000);
    assert_eq!(judge(&m, &up, NOW), (Health::Ok, vec![]));
}

#[test]
fn every_problem_is_listed_and_the_worst_sets_the_health() {
    let mut s = running(NOW);
    s.window_fps_milli = Some(40_000);
    s.window_luma_p99 = Some(0);
    let (h, p) = judge(&meta(Some("10.77.9.80:6000")), &s, NOW);
    assert_eq!(h, Health::Bad);
    assert_eq!(p.len(), 3, "{p:?}");
}

#[test]
fn the_status_carries_the_contract_fields() {
    let machine =
        rig_service::machine_from_json(r#"{"name": "cam2", "addresses": ["10.77.9.62"]}"#).unwrap();
    let v = render_status(&meta(None), &running(NOW), NOW, (Some(machine), None));
    assert_eq!(v["app"], "camera-box");
    assert_eq!(v["version"], "1.9.4+g0123456789");
    assert_eq!(v["run_id"], "b0a1:12345");
    assert_eq!(v["health"], "ok");
    assert_eq!(v["problems"], Value::Array(vec![]));
    assert_eq!(v["contract"], 2);
    assert_eq!(v["machine"]["name"], "cam2");
    assert_eq!(v["machine"]["addresses"][0], "10.77.9.62");
    assert_eq!(v["machine_error"], Value::Null);
    assert_eq!(v["state"], "on");
    assert_eq!(v["switchable"], false);
}

#[test]
fn an_unreadable_machine_file_warns_and_a_missing_one_does_not() {
    let v = render_status(&meta(None), &running(NOW), NOW, (None, None));
    assert_eq!(
        (v["health"].as_str(), v["machine"].is_null()),
        (Some("ok"), true)
    );
    let v = render_status(
        &meta(None),
        &running(NOW),
        NOW,
        (None, Some("bad json".into())),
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
    let dir = std::env::temp_dir().join(format!("cambox-status-91-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("machine.json");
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
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_server_answers_the_status_beside_the_counters() {
    let f = std::path::Path::new("/nonexistent/vstack91/machine.json");
    let s = running(NOW);
    let status = render_route(PATH, &meta(None), &s, NOW, f).expect("status");
    let v: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(
        (v["app"].as_str(), v["health"].as_str()),
        (Some("camera-box"), Some("ok"))
    );
    let video = render_route("/video.json", &meta(None), &s, NOW, f).expect("video");
    assert_eq!(
        serde_json::from_str::<Value>(&video).unwrap()["kind"],
        "cambox"
    );
    assert_eq!(render_route("/nope", &meta(None), &s, NOW, f), None);
    let (r, _) = cambox_video_http::route(Some("GET /api/status HTTP/1.1\r\n\r\n"), |p| {
        render_route(p, &meta(None), &s, NOW, f)
    });
    assert_eq!(r.status, 200);
}
