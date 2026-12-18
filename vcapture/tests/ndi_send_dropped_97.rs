//! vstack#97 item 5: the NDI frames the `ndi-send` thread could not send because the receiver was
//! late are served on `video.json`'s NDI connection, apart from the frames that went out.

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

#[test]
fn ndi_frames_dropped_behind_a_late_receiver_are_served_apart_from_the_sent_ones() {
    let c = CamboxVideoCounters::default();
    c.note_capture_window(&CaptureWindow {
        captured: 300,
        sent: 300,
        ..CaptureWindow::default()
    });
    c.note_ndi_dropped(3);
    c.note_capture_window(&CaptureWindow {
        captured: 300,
        sent: 300,
        ..CaptureWindow::default()
    });
    c.note_ndi_dropped(0);
    c.note_ndi_dropped(2);
    let doc = render_json(&meta(), &c.snapshot(), 1_795_142_960_000);
    let ndi = &doc["connections"][0];
    assert_eq!(ndi["kind"], "ndi");
    assert_eq!(ndi["frames_dropped_busy"], 5);
    assert_eq!(
        ndi["frames_sent"], 595,
        "600 handed to NDI, 5 of them never sent"
    );
    // an NDI-only loss: the capture lost nothing
    assert_eq!(doc["capture_lost"], 0);
    assert_eq!(doc["capture_frames"], 600);
}

#[test]
fn no_late_receiver_means_every_handed_frame_was_sent() {
    let c = CamboxVideoCounters::default();
    c.note_capture_window(&CaptureWindow {
        captured: 300,
        sent: 300,
        ..CaptureWindow::default()
    });
    let doc = render_json(&meta(), &c.snapshot(), 1_795_142_960_000);
    assert_eq!(doc["connections"][0]["frames_dropped_busy"], 0);
    assert_eq!(doc["connections"][0]["frames_sent"], 300);
}
