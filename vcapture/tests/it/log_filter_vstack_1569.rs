//! Issue 1569: the vstack crates the binary re-exports since issue 1487 (`av_capture`, `av_ndi`)
//! log under their OWN target, so the binary's filter must name them. Without `av_capture` the
//! `capture device dropped N frame(s)` WARN never reached the burn log, the issue-1482 window scope
//! found no drop line and kept the whole-run count (painter start + stop drops) for the cam-leg gate.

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
fn a_capture_drop_line_reaches_the_journal_at_both_levels() {
    for debug in [false, true] {
        let text = logged_through_the_filter(debug, || {
            let mut tally = camera_box::capture::CaptureTally::default();
            tally.record_sequence(10);
            tally.record_sequence(13);
            assert_eq!(tally.dropped_captures(), 2);
        });
        assert!(
            text.contains("capture device dropped 2 frame(s)"),
            "debug={debug}: the av_capture drop line was filtered out: {text:?}"
        );
        assert!(
            text.contains("(total dropped 2)"),
            "debug={debug}: the drop line lost the running total the 1482 window scope reads: {text:?}"
        );
    }
}

#[test]
fn the_ndi_crate_is_named_at_both_levels() {
    assert!(camera_box::log_filter::directives(false).contains("av_ndi=info"));
    // vstack#166: what our own library tells
    assert!(camera_box::log_filter::directives(false).contains(",nstack=info"));
    assert!(camera_box::log_filter::directives(true).contains(",nstack=debug"));
    assert!(camera_box::log_filter::directives(true).contains("av_ndi=debug"));
}

#[test]
fn the_capture_crate_is_named_at_both_levels() {
    assert!(camera_box::log_filter::directives(false).contains("av_capture=info"));
    assert!(camera_box::log_filter::directives(true).contains("av_capture=debug"));
}
