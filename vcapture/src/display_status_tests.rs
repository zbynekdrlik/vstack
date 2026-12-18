use super::*;

#[test]
fn a_display_that_never_started_reads_off() {
    let s = DisplayStatus::default().snapshot(Instant::now());
    let j = s.to_json();
    assert_eq!(j["state"], "off");
    assert_eq!(j["connected"], Value::Null);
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
    d.note_connectors(Some(vec!["HDMI-A-1".into()]));
    d.note_phase(DisplayPhase::Searching);
    d.note_connected("STRIH-SNV (interkom)");
    d.note_presented(t0);
    d.note_presented(t0 + Duration::from_millis(16));
    let s = d.snapshot(t0 + Duration::from_millis(516));
    assert_eq!(s.last_frame_age_ms, Some(500));
    assert!(s.drawing());
    assert_eq!(s.connected(), Some(true));
    let j = s.to_json();
    assert_eq!(j["state"], "connected");
    assert_eq!(j["connected"], true);
    assert_eq!(j["connectors"], json!(["HDMI-A-1"]));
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
    d.note_connected("STRIH-PP (interkom)");
    d.note_connectors(Some(vec![]));
    d.note_phase(DisplayPhase::NoMonitor);
    let s = d.snapshot(Instant::now());
    assert_eq!(s.connected(), Some(false));
    assert_eq!(s.source, None, "nothing is shown without a monitor");
    assert_eq!(s.to_json()["state"], "no_monitor");
    // an unknown sysfs layout is neither
    d.note_connectors(None);
    assert_eq!(d.snapshot(Instant::now()).connected(), None);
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
fn a_connected_phase_keeps_the_source_it_connected_to() {
    let d = DisplayStatus::default();
    d.note_connected("STRIH-SNV (interkom)");
    d.note_phase(DisplayPhase::Connected);
    assert_eq!(
        d.snapshot(Instant::now()).source.as_deref(),
        Some("STRIH-SNV (interkom)")
    );
}

#[test]
fn failed_writes_are_counted_with_the_last_error() {
    let d = DisplayStatus::default();
    d.note_write_error("EIO");
    d.note_write_error("ENODEV");
    let j = d.snapshot(Instant::now()).to_json();
    assert_eq!(j["write_errors"], 2);
    assert_eq!(j["last_error"], "ENODEV");
    assert_eq!(j["frames_presented"], 0);
}
