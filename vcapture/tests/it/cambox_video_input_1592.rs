//! Issue 1592 (owner 12.12.2026, the Poprad concert): `:8896/video.json` carries the camera's INPUT.
//!
//! cam4 came up as 1280x720 @ 25 fps from the Teradek receiver and cam1 / cam3 went black near the
//! end, and nothing outside the box could tell: the page served only the loss counters. It now also
//! serves the negotiated capture format (known at the open), and the newest 5-s window's capture fps,
//! luma p99 and a black flag (p99 under `luma_levels::BLACK_P99_BAR`), plus when that window ended.
//! The keys are additive: the schema stays 1 (dcontroller refuses a newer schema).

use camera_box::cambox_video_stats::{
    render_json, CamboxVideoCounters, CounterSnapshot, InputWindow, NodeMeta, SCHEMA,
};
use camera_box::luma_levels::{is_black, BLACK_P99_BAR, LIMITED_RANGE_BLACK};
use serde_json::Value;

fn meta() -> NodeMeta {
    NodeMeta {
        node: "cam4".into(),
        ndi_name: "CAM4 (usb)".into(),
        jxs_target: None,
        jxs_target_name: None,
        // 2026-11-20T02:49:10Z
        run_start_unix_ms: 1_795_142_950_000,
        run_id: Some("b0a1:12345".into()),
        version: "1.8.31".into(),
    }
}

fn doc(c: &CamboxVideoCounters) -> Value {
    render_json(&meta(), &c.snapshot(), 1_795_143_005_000)
}

#[test]
fn before_the_open_and_the_first_window_every_input_key_is_null_and_the_schema_stays_1() {
    let v = render_json(&meta(), &CounterSnapshot::default(), 1_795_143_005_000);
    assert_eq!(
        v["schema"], 1,
        "additive keys: dcontroller refuses a schema above 1"
    );
    assert_eq!(v["schema"], SCHEMA);
    for key in [
        "capture_format",
        "capture_fps",
        "luma_p99",
        "black",
        "capture_window_at",
    ] {
        assert!(v.get(key).is_some(), "{key} is always listed");
        assert_eq!(v[key], Value::Null, "{key} is null before it is known");
    }
}

#[test]
fn the_negotiated_format_is_served_as_width_height_and_fps() {
    let c = CamboxVideoCounters::default();
    c.note_capture_format(1920, 1080, 60, 1);
    let v = doc(&c);
    assert_eq!(v["capture_format"]["width"], 1920);
    assert_eq!(v["capture_format"]["height"], 1080);
    assert_eq!(v["capture_format"]["fps"], 60.0);

    // the 12.12 cam4 case: the Teradek receiver's 720p25 at the open
    let c = CamboxVideoCounters::default();
    c.note_capture_format(1280, 720, 25, 1);
    let v = doc(&c);
    assert_eq!(v["capture_format"]["width"], 1280);
    assert_eq!(v["capture_format"]["height"], 720);
    assert_eq!(v["capture_format"]["fps"], 25.0);

    // 59.94 = 60000/1001, rounded to the thousandth
    let c = CamboxVideoCounters::default();
    c.note_capture_format(1920, 1080, 60000, 1001);
    assert_eq!(doc(&c)["capture_format"]["fps"], 59.94);

    // a zero denominator is no rate: the rate is null, the size is still served
    let c = CamboxVideoCounters::default();
    c.note_capture_format(1920, 1080, 60, 0);
    let v = doc(&c);
    assert_eq!(v["capture_format"]["width"], 1920);
    assert_eq!(v["capture_format"]["fps"], Value::Null);
}

#[test]
fn a_window_serves_its_fps_luma_black_and_end_time() {
    let c = CamboxVideoCounters::default();
    c.note_capture_input(&InputWindow {
        fps: 59.8,
        luma_p99: Some(180),
        // 2026-11-20T02:50:00Z
        at_unix_ms: 1_795_143_000_000,
    });
    let v = doc(&c);
    assert_eq!(v["capture_fps"], 59.8);
    assert_eq!(v["luma_p99"], 180);
    assert_eq!(v["black"], false);
    assert_eq!(v["capture_window_at"], "2026-11-20T02:50:00Z");
}

#[test]
fn the_grabbers_all_black_fill_reads_black_and_the_newest_window_wins() {
    let c = CamboxVideoCounters::default();
    c.note_capture_input(&InputWindow {
        fps: 60.0,
        luma_p99: Some(200),
        at_unix_ms: 1_795_143_000_000,
    });
    // the 12.12 cam1 / cam3 / cam4 black windows: `capture luma: p1=0 p99=0`
    c.note_capture_input(&InputWindow {
        fps: 60.0,
        luma_p99: Some(0),
        at_unix_ms: 1_795_143_005_000,
    });
    let v = doc(&c);
    assert_eq!(v["luma_p99"], 0);
    assert_eq!(v["black"], true);
    assert_eq!(v["capture_window_at"], "2026-11-20T02:50:05Z");
}

#[test]
fn a_window_without_a_luma_sample_serves_no_black_verdict() {
    let c = CamboxVideoCounters::default();
    c.note_capture_input(&InputWindow {
        fps: 12.4,
        luma_p99: None,
        at_unix_ms: 1_795_143_000_000,
    });
    let v = doc(&c);
    assert_eq!(v["capture_fps"], 12.4);
    assert_eq!(v["luma_p99"], Value::Null);
    assert_eq!(
        v["black"],
        Value::Null,
        "no sample is unknown, never a false non-black"
    );
}

#[test]
fn a_rate_that_is_no_number_is_served_as_null() {
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        let c = CamboxVideoCounters::default();
        c.note_capture_input(&InputWindow {
            fps: bad,
            luma_p99: Some(100),
            at_unix_ms: 1_795_143_000_000,
        });
        assert_eq!(doc(&c)["capture_fps"], Value::Null, "{bad}");
    }
}

#[test]
fn the_black_bar_takes_video_black_and_the_grabber_fill_and_nothing_lit() {
    assert!(is_black(0), "the grabber's no-signal fill (12.12)");
    assert!(is_black(LIMITED_RANGE_BLACK), "a picture at video black");
    assert!(is_black(BLACK_P99_BAR - 1));
    assert!(!is_black(BLACK_P99_BAR));
    assert!(!is_black(180));
}

// ---- the capture loop feeds it (static anchors over src/main.rs, the loop is not unit-testable)

fn main_rs() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).expect("main.rs")
}

#[test]
fn the_format_is_noted_once_from_the_open_before_the_capture_thread() {
    let s = main_rs();
    let call = "video_counters.note_capture_format(";
    assert_eq!(s.matches(call).count(), 1);
    let at = s.find(call).unwrap();
    let open = s
        .find("VideoCapture::open_with_controls(")
        .expect("the open");
    let spawn = s
        .find("capture_thread.spawn(move ||")
        .expect("capture spawn");
    assert!(
        open < at && at < spawn,
        "noted after the open, before the loop"
    );
    let args = &s[at..at + 200];
    assert!(
        args.contains("frame_rate.numerator") && args.contains("frame_rate.denominator"),
        "{args}"
    );
}

#[test]
fn every_report_window_notes_its_input_once_inside_the_five_second_block() {
    let s = main_rs();
    let call = "video_counters.note_capture_input(";
    assert_eq!(s.matches(call).count(), 1);
    let at = s.find(call).unwrap();
    let fold = s.find("video_counters.note_capture_window(").unwrap();
    let block = s.find("if elapsed.as_secs() >= 5 {").expect("report block");
    let reset = s[block..].find("emit_count = 0;").expect("window reset") + block;
    assert!(
        fold < at && at < reset,
        "beside the loss fold, before the reset"
    );
    let args = &s[at..at + 400];
    assert!(
        args.contains("cap_fps") && args.contains("last_luma"),
        "{args}"
    );
}

/// vstack#190: and judges the camera's rate by it, which a card's own picture has no part in.
#[test]
fn every_report_window_judges_the_cameras_rate_once() {
    let s = main_rs();
    let note = "video_counters.note_camera_rate(camera_rate.wrong());";
    let judge = "camera_rate.window(cap_fps, elapsed, no_signal)";
    let signal = "let no_signal = camera_signal.known() == Some(false);";
    for call in [note, judge, signal] {
        assert_eq!(s.matches(call).count(), 1, "{call}");
    }
    let at = |what: &str| s.find(what).unwrap();
    let order = [
        at("if elapsed.as_secs() >= 5 {"),
        at(signal),
        at(judge),
        at(note),
        at("video_counters.note_capture_input("),
    ];
    assert!(order.is_sorted(), "{order:?}");
}
