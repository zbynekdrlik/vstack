//! vstack#106: video.json serves the cameraman HDMI preview (`display`), so dcontroller's rig
//! readiness check (dcontroller#294) reads "the cameraman screen is on and showing" per camera:
//! `display.connected` and `display.drawing`.

use std::sync::Arc;
use std::time::Instant;

use camera_box::cambox_video_stats::{render_json, CamboxVideoCounters, NodeMeta};
use camera_box::display_status::{DisplayStatus, ShownBy};

fn meta() -> NodeMeta {
    NodeMeta {
        node: "cam4".into(),
        ndi_name: "usb".into(),
        jxs_target: None,
        jxs_target_name: None,
        run_start_unix_ms: 1_795_142_950_000,
        run_id: None,
        version: "1.9.13".into(),
    }
}

#[test]
fn video_json_serves_what_the_display_thread_noted() {
    let status = Arc::new(DisplayStatus::default());
    let counters = CamboxVideoCounters::with_display(Arc::clone(&status));
    status.note_framebuffer("/dev/fb0", 1920, 1080);
    status.note_connectors(Some(vec!["card1-HDMI-A-1".into()]));
    status.note_receiving("STRIH-PP (interkom)");
    status.note_presented(Instant::now());
    let doc = render_json(&meta(), &counters.snapshot(), 1_795_142_960_000);
    let d = &doc["display"];
    assert_eq!(d["state"], "receiving");
    assert_eq!(d["connected"], true);
    assert_eq!(d["drawing"], true);
    assert_eq!(d["source"], "STRIH-PP (interkom)");
    assert_eq!(d["frames_presented"], 1);
    assert_eq!(d["framebuffer"]["width"], 1920);
    // the monitor is switched off: the next read shows it, and that the work goes on (vstack#207)
    status.note_connectors(Some(vec![]));
    status.note_presenter(Some(ShownBy::Memory));
    let doc = render_json(&meta(), &counters.snapshot(), 1_795_142_961_000);
    let d = &doc["display"];
    assert_eq!(
        (&d["connected"], &d["drawing"]),
        (&false.into(), &true.into())
    );
    assert_eq!(d["presenter"], "memory");
}

#[test]
fn counters_without_a_display_thread_serve_it_off() {
    let doc = render_json(
        &meta(),
        &CamboxVideoCounters::default().snapshot(),
        1_795_142_960_000,
    );
    assert_eq!(doc["display"]["state"], "off");
    assert_eq!(doc["display"]["drawing"], false);
}

/// vstack#134: the camera is switched off: the monitor is not the preview's any more.
#[test]
fn a_stopped_display_reads_as_off_and_keeps_its_count() {
    let status = Arc::new(DisplayStatus::default());
    let counters = CamboxVideoCounters::with_display(Arc::clone(&status));
    status.note_connectors(Some(vec!["card1-HDMI-A-1".into()]));
    status.note_receiving("STRIH-PP (interkom)");
    status.note_presented(Instant::now());
    counters.note_capture_stopped();
    let d = &render_json(&meta(), &counters.snapshot(), 0)["display"];
    assert_eq!((&d["state"], &d["drawing"]), (&"off".into(), &false.into()));
    assert_eq!(d["source"], serde_json::Value::Null);
    assert_eq!(d["frames_presented"], 1);
}
