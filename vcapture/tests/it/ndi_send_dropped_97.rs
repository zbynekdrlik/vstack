//! vstack#97 item 5: what the `ndi-send` thread sent and the frames a newer one replaced while
//! they waited for its send are served on `video.json`'s NDI connection, and the status judges the
//! NDI output by what actually went out.

use camera_box::cambox_video_stats::{render_json, CamboxVideoCounters, CaptureWindow, NodeMeta};

fn meta() -> NodeMeta {
    NodeMeta {
        node: "cam6".into(),
        ndi_name: "usb".into(),
        jxs_target: None,
        jxs_target_name: None,
        run_start_unix_ms: 1_795_142_950_000,
        run_id: None,
        version: "1.9.12".into(),
    }
}

fn handed(sent_by_thread: u64, dropped: u64) -> CaptureWindow {
    CaptureWindow {
        captured: 300,
        sent: 300,
        ndi_sent: Some(sent_by_thread),
        ndi_dropped: dropped,
        ..CaptureWindow::default()
    }
}

#[test]
fn ndi_frames_dropped_behind_a_late_receiver_are_served_apart_from_the_sent_ones() {
    let c = CamboxVideoCounters::default();
    c.note_capture_window(&handed(298, 3));
    c.note_capture_window(&handed(299, 2));
    let doc = render_json(&meta(), &c.snapshot(), 1_795_142_960_000);
    let ndi = &doc["connections"][0];
    assert_eq!(ndi["kind"], "ndi");
    assert_eq!(ndi["frames_dropped_busy"], 5);
    assert_eq!(ndi["frames_sent"], 597, "what the send thread finished");
    // an NDI-only loss: the capture lost nothing
    assert_eq!(doc["capture_lost"], 0);
    assert_eq!(doc["capture_frames"], 600);
}

#[test]
fn a_window_the_stuck_send_sent_nothing_in_is_judged_by_what_went_out() {
    let c = CamboxVideoCounters::default();
    c.note_capture_window(&handed(0, 299));
    let s = c.snapshot();
    assert_eq!(s.window_captured, Some(300));
    assert_eq!(
        s.window_sent,
        Some(0),
        "300 handed over, none sent: the status reads 'sent none to NDI'"
    );
}

#[test]
fn frames_sent_where_they_were_emitted_count_as_sent() {
    // the cam1 burn thread sends where it emits: no hand-off, `sent` is what NDI sent
    let c = CamboxVideoCounters::default();
    c.note_capture_window(&CaptureWindow {
        captured: 300,
        sent: 300,
        ..CaptureWindow::default()
    });
    let s = c.snapshot();
    assert_eq!(s.window_sent, Some(300));
    let doc = render_json(&meta(), &s, 1_795_142_960_000);
    assert_eq!(doc["connections"][0]["frames_dropped_busy"], 0);
    assert_eq!(doc["connections"][0]["frames_sent"], 300);
}
