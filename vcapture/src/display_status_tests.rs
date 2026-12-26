use super::*;

#[test]
fn a_display_that_never_started_reads_off() {
    let s = DisplayStatus::default().snapshot(Instant::now());
    let j = s.to_json();
    assert_eq!(j["state"], "off");
    assert_eq!(j["mode"], Value::Null);
    assert_eq!(j["connected"], false);
    assert_eq!(j["drawing"], false);
    assert_eq!(j["frames_presented"], 0);
    assert_eq!(j["source"], Value::Null);
    assert_eq!(j["framebuffer"], Value::Null);
}

/// The readiness check's case: a monitor on HDMI, the strih feed drawn just now.
#[test]
fn a_monitor_showing_the_strih_feed_is_connected_and_drawing() {
    let d = DisplayStatus::default();
    let t0 = Instant::now();
    d.note_phase(DisplayPhase::WaitingForFramebuffer);
    d.note_framebuffer("/dev/fb0", 1920, 1080);
    d.note_connectors(Some(vec!["card1-HDMI-A-1".into()]));
    d.note_phase(DisplayPhase::Searching);
    d.note_receiving("STRIH-SNV (interkom)");
    d.note_presented(t0);
    d.note_presented(t0 + Duration::from_millis(16));
    let s = d.snapshot(t0 + Duration::from_millis(516));
    assert_eq!(s.last_frame_age_ms, Some(500));
    assert!(s.drawing());
    assert!(s.connected());
    let j = s.to_json();
    assert_eq!(j["state"], "receiving");
    assert_eq!(j["connected"], true);
    assert_eq!(j["connectors"], json!(["card1-HDMI-A-1"]));
    assert_eq!(
        j["framebuffer"],
        json!({"device": "/dev/fb0", "width": 1920, "height": 1080})
    );
    assert_eq!(j["source"], "STRIH-SNV (interkom)");
    assert_eq!(j["drawing"], true);
    assert_eq!(j["last_frame_age_ms"], 500);
    assert_eq!(j["frames_presented"], 2);
    assert_eq!(j["write_errors"], 0);
    assert_eq!(j["last_error"], Value::Null);
    assert_eq!(j["last_error_age_ms"], Value::Null);
}

#[test]
fn drawing_ends_two_seconds_after_the_last_frame() {
    let d = DisplayStatus::default();
    let t0 = Instant::now();
    d.note_presented(t0);
    assert!(d.snapshot(t0 + DRAWING_WITHIN).drawing());
    assert!(!d
        .snapshot(t0 + DRAWING_WITHIN + Duration::from_millis(1))
        .drawing());
    assert_eq!(DRAWING_WITHIN, Duration::from_secs(2));
}

#[test]
fn an_unplugged_monitor_reads_not_connected_and_no_source() {
    let d = DisplayStatus::default();
    d.note_receiving("STRIH-PP (interkom)");
    d.note_connectors(Some(vec![]));
    d.note_phase(DisplayPhase::NoMonitor);
    let s = d.snapshot(Instant::now());
    assert!(!s.connected());
    assert_eq!(s.source, None, "nothing is shown without a monitor");
    assert_eq!(s.to_json()["state"], "no_monitor");
    // an unknown sysfs layout renders (the display thread's own gate) once the framebuffer is
    // open, so it reads connected
    d.note_framebuffer("/dev/fb0", 1920, 1080);
    d.note_connectors(None);
    let s = d.snapshot(Instant::now());
    assert!(s.connected());
    assert_eq!(s.to_json()["connectors"], Value::Null);
}

/// vstack#119: layout 3 shows the local camera too, and video.json names the double press's choice.
#[test]
fn layout_3_reads_as_camera_info_with_the_local_source_and_its_mode() {
    let switch = crate::preview_tap::PreviewSwitch::new();
    let d = DisplayStatus::following(std::sync::Arc::clone(&switch));
    // the mode follows the switch at once, before the display thread notes anything
    assert_eq!(d.snapshot(Instant::now()).mode, Some("interkom"));
    switch.toggle();
    assert_eq!(d.snapshot(Instant::now()).mode, Some("camera"));
    switch.toggle();
    d.note_phase(DisplayPhase::CameraInfo);
    let s = d.snapshot(Instant::now());
    assert_eq!(s.source.as_deref(), Some("local"));
    assert_eq!(s.mode, Some("camera_info"));
    let j = s.to_json();
    assert_eq!(j["state"], "camera_info");
    assert_eq!(j["mode"], "camera_info");
    switch.toggle();
    d.note_phase(DisplayPhase::NoMonitor);
    let j = d.snapshot(Instant::now()).to_json();
    assert_eq!(
        (j["state"].as_str(), j["mode"].as_str()),
        (Some("no_monitor"), Some("interkom"))
    );
    assert_eq!(j["source"], Value::Null);
}

#[test]
fn the_local_camera_reads_as_source_local_and_searching_clears_it() {
    let d = DisplayStatus::default();
    d.note_phase(DisplayPhase::Local);
    let s = d.snapshot(Instant::now());
    assert_eq!(s.source.as_deref(), Some("local"));
    assert_eq!(s.to_json()["state"], "local");
    d.note_phase(DisplayPhase::Searching);
    let s = d.snapshot(Instant::now());
    assert_eq!(s.source, None);
    assert_eq!(s.to_json()["state"], "searching");
    d.note_phase(DisplayPhase::WaitingForFramebuffer);
    assert_eq!(
        d.snapshot(Instant::now()).to_json()["state"],
        "waiting_for_framebuffer"
    );
}

#[test]
fn a_receiving_phase_keeps_the_source_it_receives() {
    let d = DisplayStatus::default();
    d.note_receiving("STRIH-SNV (interkom)");
    d.note_phase(DisplayPhase::Receiving);
    assert_eq!(
        d.snapshot(Instant::now()).source.as_deref(),
        Some("STRIH-SNV (interkom)")
    );
}

#[test]
fn failed_writes_are_counted_with_the_last_error() {
    let d = DisplayStatus::default();
    let t0 = Instant::now();
    d.note_write_error("EIO", t0);
    d.note_write_error("ENODEV", t0 + Duration::from_millis(100));
    let j = d.snapshot(t0 + Duration::from_millis(1_100)).to_json();
    assert_eq!(j["write_errors"], 2);
    assert_eq!(j["last_error"], "ENODEV");
    assert_eq!(j["last_error_age_ms"], 1_000, "a past error reads as past");
    assert_eq!(j["frames_presented"], 0);
}

/// PP cam4 18.12.2026 20:50 (v1.9.12): no /dev/fb0, every HDMI connector disconnected, and
/// video.json read `connected: true`. The display thread had not read a connector yet, so it knows
/// no monitor; the wait for the framebuffer reads them.
#[test]
fn a_display_waiting_for_its_framebuffer_is_connected_only_by_what_it_read() {
    let d = DisplayStatus::default();
    d.note_phase(DisplayPhase::WaitingForFramebuffer);
    let s = d.snapshot(Instant::now());
    assert!(!s.connected(), "no connector read yet");
    assert_eq!(s.to_json()["connected"], false);
    d.note_connectors(Some(vec![]));
    assert!(!d.snapshot(Instant::now()).connected(), "all disconnected");
    d.note_connectors(Some(vec!["card0-HDMI-A-1".into()]));
    let s = d.snapshot(Instant::now());
    assert!(s.connected(), "a monitor plugged in before /dev/fb0 exists");
    assert_eq!(s.to_json()["state"], "waiting_for_framebuffer");
}

/// Review of the fix (vstack#106): a box without a DRM driver has no /dev/fb0 and no connector
/// status files, so the read gives an unknown layout (None). Nothing renders without a
/// framebuffer, so that is not connected.
#[test]
fn an_unknown_layout_without_a_framebuffer_is_not_connected() {
    let d = DisplayStatus::default();
    d.note_phase(DisplayPhase::WaitingForFramebuffer);
    d.note_connectors(None);
    let s = d.snapshot(Instant::now());
    assert!(!s.connected(), "no framebuffer, nothing renders");
    assert_eq!(s.to_json()["connected"], false);
    assert_eq!(s.to_json()["connectors"], Value::Null);
    d.note_framebuffer("/dev/fb0", 1920, 1080);
    assert!(d.snapshot(Instant::now()).connected());
}

/// vstack#178: whether the pictures are whole on the monitor, or can tear.
#[test]
fn video_json_names_how_the_picture_is_shown() {
    let d = DisplayStatus::default();
    let read = |d: &DisplayStatus| d.snapshot(Instant::now()).to_json()["presenter"].clone();
    assert_eq!(read(&d), Value::Null);
    d.note_presenter(Some(PresenterKind::Kms));
    assert_eq!(read(&d), "kms");
    d.note_presenter(Some(PresenterKind::Fbdev));
    assert_eq!(read(&d), "fbdev");
    d.note_stopped();
    assert_eq!(read(&d), Value::Null);
}
