//! vstack#93 (camera-box#1387): video.json tells a slow source clock apart from lost pictures.

use camera_box::cambox_video_stats::{render_json, CamboxVideoCounters, CaptureWindow, NodeMeta};
use serde_json::Value;

fn meta() -> NodeMeta {
    NodeMeta {
        node: "cam7".into(),
        ndi_name: "CAM7 (usb)".into(),
        jxs_target: None,
        jxs_target_name: None,
        run_start_unix_ms: 1_795_142_950_000,
        run_id: Some("b0a1:12345".into()),
        version: "1.9.5".into(),
    }
}

fn window(captured: u64, sent: u64, dropped_total: u64) -> CaptureWindow {
    CaptureWindow {
        captured,
        sent,
        capture_dropped_total: dropped_total,
        corrupted_total: 0,
        starvation_repeats: 0,
        blind_shed: 0,
        ndi_sent: None,
        ndi_dropped: 0,
        ndi_off: false,
    }
}

fn doc(c: &CamboxVideoCounters) -> Value {
    render_json(&meta(), &c.snapshot(), 1_795_143_005_000)
}

#[test]
fn a_slow_source_clock_repeats_pictures_but_loses_none() {
    // a source 119 ppm slow: every few windows the grid repeats one picture, no device gap
    let c = CamboxVideoCounters::default();
    c.note_capture_window(&window(299, 300, 0));
    c.note_capture_clock(0, Some(-119.2));
    c.note_capture_window(&window(300, 300, 0));
    c.note_capture_window(&window(299, 300, 0));
    c.note_capture_clock(0, Some(-119.4));
    let v = doc(&c);
    assert_eq!(v["capture_lost"], 2);
    assert_eq!(v["capture_gap_pictures"], 0);
    assert_eq!(v["capture_lost_pictures"], 0);
    assert_eq!(v["source_rate_ppm"], -119.4);
}

#[test]
fn lost_pictures_are_the_sequence_gaps_plus_the_timestamp_gaps() {
    let c = CamboxVideoCounters::default();
    c.note_capture_window(&window(297, 300, 1));
    c.note_capture_clock(2, None);
    let s = c.snapshot();
    assert_eq!((s.capture_gap_pictures, s.source_rate_ppm_milli), (2, None));
    let v = doc(&c);
    assert_eq!(v["capture_lost"], 3);
    assert_eq!(v["capture_dropped"], 1);
    assert_eq!(v["capture_gap_pictures"], 2);
    assert_eq!(v["capture_lost_pictures"], 3);
    assert_eq!(v["source_rate_ppm"], Value::Null);
}

#[test]
fn the_gap_pictures_are_the_counters_total_and_the_ppm_its_newest() {
    let c = CamboxVideoCounters::default();
    c.note_capture_clock(3, Some(12.5));
    c.note_capture_clock(5, Some(-0.25));
    let s = c.snapshot();
    assert_eq!(
        (s.capture_gap_pictures, s.source_rate_ppm_milli),
        (5, Some(-250))
    );
    // a fit not ready again (a re-seed) forgets the old reading
    c.note_capture_clock(5, None);
    assert_eq!(c.snapshot().source_rate_ppm_milli, None);
    // a non-finite reading is no reading
    c.note_capture_clock(5, Some(f64::NAN));
    assert_eq!(c.snapshot().source_rate_ppm_milli, None);
    // a source locked to the grid reads a tiny negative, never "unknown"
    c.note_capture_clock(5, Some(-0.001));
    assert_eq!(c.snapshot().source_rate_ppm_milli, Some(-1));
}

#[test]
fn the_capture_loop_hands_its_gap_count_and_source_rate_to_the_counters() {
    let main =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).unwrap();
    assert_eq!(
        main.matches("video_counters.note_capture_clock(").count(),
        1
    );
    let at = main.find("video_counters.note_capture_clock(").unwrap();
    let call = &main[at..at + 300];
    assert!(call.contains("picture_gaps.missing()"), "{call}");
    // every delivered frame feeds the gap counter, once
    assert_eq!(main.matches("picture_gaps.note(").count(), 1);
    assert!(
        call.contains("capture_phase.source_rate_ppm(out_interval_ns)"),
        "{call}"
    );
}
