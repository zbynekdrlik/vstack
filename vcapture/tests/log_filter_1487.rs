//! Issue 1487: the camera-box binary's log filter passes every crate that logs for it. A target
//! is a module path, so a line from `rig_core::affinity` never matches a bare `camera_box`
//! directive: the pin and realtime failure WARNs would leave the journal with no error.

#![cfg(target_os = "linux")]

use std::io::Write;
use std::sync::{Arc, Mutex};

use tracing_subscriber::EnvFilter;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What the binary's real filter lets through while `run` logs.
fn logged_through_the_filter(debug: bool, run: impl FnOnce()) -> String {
    let out = Captured::default();
    let writer = out.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(camera_box::log_filter::directives(debug)))
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    let text = out.0.lock().unwrap().clone();
    String::from_utf8(text).unwrap()
}

#[test]
fn an_affinity_line_reaches_the_journal_at_both_levels() {
    for debug in [false, true] {
        // Logs one INFO or WARN line whatever the box's cores allow.
        let text = logged_through_the_filter(debug, || {
            camera_box::affinity::pin_off_capture_core("log-filter-test");
        });
        assert!(
            text.contains("log-filter-test thread"),
            "debug={debug}: the affinity line was filtered out: {text:?}"
        );
    }
}

#[test]
fn the_jpeg_xs_crate_is_named_at_both_levels() {
    // Read the directive, not a logged line: EnvFilter matches a target by string prefix, so
    // `camera_box=` alone passes `camera_box_jxs::...` and a logged line could never fail here.
    assert!(camera_box::log_filter::directives(false).contains("camera_box_jxs=info"));
    assert!(camera_box::log_filter::directives(true).contains("camera_box_jxs=debug"));
}

/// vstack#114: who attached to the frame tap and that it left, logged by the tap's own crate.
#[test]
fn the_frame_taps_crate_is_named_at_both_levels() {
    assert!(camera_box::log_filter::directives(false).contains("frame_tap=info"));
    assert!(camera_box::log_filter::directives(true).contains("frame_tap=debug"));
}

#[test]
fn the_binary_uses_these_directives() {
    let main =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).unwrap();
    assert!(main.contains("EnvFilter::new(camera_box::log_filter::directives(args.debug))"));
    assert!(!main.contains("EnvFilter::new(\"camera_box"));
}

/// vstack#72 (18.12.2026, camera-box's deploy gate): since the rename the binary's own lines are
/// logged under its crate name `vcapture` (main.rs: "Streaming: ...", "NDI sender ready", "#707",
/// "#944"), which the lib's `camera_box` directive never matched. They must reach the journal at
/// both levels: camera-box's deploy gate, verify-device and the watchdogs read them.
#[test]
fn the_binarys_own_lines_reach_the_journal_at_both_levels() {
    for debug in [false, true] {
        let text = logged_through_the_filter(debug, || {
            tracing::info!(target: "vcapture", "Streaming: 60.0 fps emitted");
        });
        assert!(
            text.contains("Streaming: 60.0 fps emitted"),
            "debug={debug}: the binary's own line was filtered out: {text:?}"
        );
    }
}
