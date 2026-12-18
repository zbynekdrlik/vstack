//! vstack#91: the capture program's rig-service status (`GET :8896/api/status`).

use camera_box::cambox_status::{
    judge, read_machine, render_route, render_status, Health, PATH, STATUS_GRACE_MS,
    WINDOW_STALE_MS,
};
use camera_box::cambox_video_http;
use camera_box::cambox_video_stats::{CounterSnapshot, NodeMeta};
use serde_json::Value;

const START: u64 = 1_795_142_950_000;
/// The snapshot's own read time, ms on the counters' monotonic clock (0 = their start).
const NOW: u64 = 120_000;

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

#[test]
fn frames_captured_but_none_sent_to_ndi_is_bad() {
    let mut s = running(NOW);
    s.window_sent = Some(0);
    let (h, p) = judge(&meta(None), &s);
    assert_eq!(h, Health::Bad);
    assert!(p[0].contains("NDI"), "{p:?}");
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
    let v = render_status(&meta(None), &running(NOW), (Some(machine), None));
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
    assert_eq!(v["switchable"], false);
}

#[test]
fn an_unreadable_machine_file_warns_and_a_missing_one_does_not() {
    let v = render_status(&meta(None), &running(NOW), (None, None));
    assert_eq!(
        (v["health"].as_str(), v["machine"].is_null()),
        (Some("ok"), true)
    );
    let v = render_status(&meta(None), &running(NOW), (None, Some("bad json".into())));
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
    let status = render_route(PATH, &meta(None), &s, START + NOW, f).expect("status");
    let v: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(
        (v["app"].as_str(), v["health"].as_str()),
        (Some("vcapture"), Some("ok"))
    );
    let video = render_route("/video.json", &meta(None), &s, START + NOW, f).expect("video");
    assert_eq!(
        serde_json::from_str::<Value>(&video).unwrap()["kind"],
        "cambox"
    );
    assert_eq!(render_route("/nope", &meta(None), &s, START + NOW, f), None);
    let (r, _) = cambox_video_http::route(Some("GET /api/status HTTP/1.1\r\n\r\n"), |p| {
        render_route(p, &meta(None), &s, START + NOW, f)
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
    // this test binary's only env writer
    std::env::set_var(PORT_ENV, "0");
    assert!(!cambox_video_http::start_from_env(
        meta(None),
        counters.clone()
    ));
    let free = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    std::env::set_var(PORT_ENV, port.to_string());
    assert!(cambox_video_http::start_from_env(meta(None), counters));
    use std::io::{Read, Write};
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(c, "GET {PATH} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).unwrap();
    assert!(
        out.starts_with("HTTP/1.1 200") && out.contains("\"app\":\"vcapture\""),
        "{out}"
    );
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

/// A link up since the start whose newest window ended at `NOW - 2000`: 6 bpp automatic, 30 fps,
/// nothing lost, no cap.
fn linked() -> CounterSnapshot {
    let mut s = running(NOW - 2_000);
    s.jxs_connected_at_ms = Some(START + 1_000);
    s.jxs_window_mono_ms = Some(NOW - 2_000);
    s.jxs_window_frames = Some(150);
    s.jxs_bpp = Some(6);
    s.jxs_window_fps_milli = Some(30_000);
    s.jxs_window_lost = Some(0);
    s.jxs_auto = Some(true);
    s.jxs_rx_cap = Some(0);
    s
}

fn link(s: &CounterSnapshot) -> Value {
    camera_box::cambox_status::jxs_link(&meta(Some("strih.lan:7002")), s).expect("a link")
}

#[test]
fn a_clean_automatic_link_is_ok_and_says_its_quality() {
    let l = link(&linked());
    assert_eq!(l["id"], "jxs");
    assert_eq!(l["to"], "strih.lan", "the target's host");
    assert_eq!(l["kind"], "jpeg-xs");
    assert_eq!(l["direction"], "up");
    assert_eq!(l["health"], "ok", "{l}");
    assert_eq!(l["problems"], serde_json::json!([]));
    assert_eq!(l["detail"], "6 bpp (auto) · 30.0 fps · lost 0/5 s");
}

#[test]
fn a_capped_lossy_or_stepped_down_link_warns_and_the_node_stays_ok() {
    let mut s = linked();
    s.jxs_rx_cap = Some(4);
    s.jxs_bpp = Some(4);
    let l = link(&s);
    assert_eq!(
        (l["health"].as_str(), l["detail"].as_str()),
        (Some("warn"), Some("4 bpp (cap 4) · 30.0 fps · lost 0/5 s"))
    );
    assert!(
        l["problems"][0]
            .as_str()
            .unwrap()
            .contains("caps the link at 4 bpp"),
        "{l}"
    );
    assert_eq!(
        judge(&meta(Some("strih.lan:7002")), &s).0,
        Health::Ok,
        "quality stays on the link"
    );

    let mut s = linked();
    s.jxs_window_lost = Some(3);
    let l = link(&s);
    assert_eq!(l["health"], "warn");
    assert!(
        l["problems"][0].as_str().unwrap().contains("lost 3 slices"),
        "{l}"
    );
    assert!(l["detail"].as_str().unwrap().ends_with("lost 3/5 s"), "{l}");

    let mut s = linked();
    s.jxs_stepped_down = Some("receiver-loss");
    s.jxs_bpp = Some(5);
    let l = link(&s);
    assert_eq!(l["health"], "warn");
    assert!(
        l["problems"][0]
            .as_str()
            .unwrap()
            .contains("stepped down to 5 (receiver-loss)"),
        "{l}"
    );
}

#[test]
fn a_link_with_no_picture_is_bad_and_a_starting_one_warns() {
    let mut s = linked();
    s.jxs_window_frames = Some(0);
    assert_eq!(link(&s)["health"], "bad", "a window of no frame");
    let mut s = linked();
    s.jxs_window_mono_ms = Some(NOW - WINDOW_STALE_MS - 1);
    assert_eq!(link(&s)["health"], "bad", "stopped");
    let mut s = read_at(1_000, 5_000);
    s.jxs_connected_at_ms = Some(START + 1_000);
    let l = link(&s);
    assert_eq!(l["health"], "warn", "inside the grace: {l}");
    assert!(
        l["problems"][0].as_str().unwrap().contains("starting"),
        "{l}"
    );
    assert_eq!(l["detail"], "no window yet");
    let mut s = linked();
    s.jxs_auto = Some(false);
    assert!(link(&s)["detail"]
        .as_str()
        .unwrap()
        .starts_with("6 bpp (fixed)"));
}

#[test]
fn the_status_carries_its_links_and_names_vcapture() {
    let m = meta(Some("strih.lan:7002"));
    let v = render_status(&m, &linked(), (None, None));
    assert_eq!(v["app"], "vcapture");
    assert_eq!(v["links"].as_array().map(Vec::len), Some(1));
    assert_eq!(v["links"][0]["to"], "strih.lan");
    let v = render_status(&meta(None), &running(NOW), (None, None));
    assert_eq!(v["links"], serde_json::json!([]), "no link, no entry");
}

#[test]
fn a_send_window_carries_the_links_quality_into_the_snapshot() {
    use camera_box::cambox_video_stats::{CamboxVideoCounters, JxsWindow};
    let c = CamboxVideoCounters::default();
    let s = c.snapshot();
    assert_eq!(
        (
            s.jxs_window_fps_milli,
            s.jxs_window_lost,
            s.jxs_auto,
            s.jxs_rx_cap,
            s.jxs_stepped_down
        ),
        (None, None, None, None, None)
    );
    let mut sw = camera_box::jxs_link::SendWindow {
        frames: 150,
        window_s: 5.0,
        bpp: 4,
        auto: true,
        rx_slices_lost: 7,
        rx_bpp_cap: 4,
        bpp_reason: Some(camera_box::jxs_auto_bpp::StepReason::ReceiverCap),
        ..Default::default()
    };
    c.note_jxs_window(1, &JxsWindow::from_send_window(&sw));
    let s = c.snapshot();
    assert_eq!(
        (
            s.jxs_window_fps_milli,
            s.jxs_window_lost,
            s.jxs_auto,
            s.jxs_rx_cap,
            s.jxs_stepped_down
        ),
        (
            Some(30_000),
            Some(7),
            Some(true),
            Some(4),
            Some("receiver-cap")
        )
    );
    // a step up clears the step down; a window of no length has no rate
    sw.bpp_reason = Some(camera_box::jxs_auto_bpp::StepReason::Clean { needed_s: 10 });
    sw.window_s = 0.0;
    sw.auto = false;
    c.note_jxs_window(2, &JxsWindow::from_send_window(&sw));
    let s = c.snapshot();
    assert_eq!(
        (s.jxs_window_fps_milli, s.jxs_auto, s.jxs_stepped_down),
        (None, Some(false), None)
    );
}
