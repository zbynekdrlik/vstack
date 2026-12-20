//! What the tap writes to the journal. A test binary of its own: the subscriber is process-wide,
//! because the lines come from the tap's thread.
#![cfg(target_os = "linux")]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use frame_tap::{Publisher, TapError, TapReader};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("the lines").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A reader that tries again in a tight loop: the journal names who came and stays short.
#[test]
fn a_storm_of_readers_is_named_and_does_not_fill_the_journal() {
    let out = Captured::default();
    let writer = out.clone();
    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .init();
    let dir = tempfile::tempdir().expect("test directory");
    let socket = dir.path().join("frames.sock");
    let p = Publisher::bind(&socket, 64, 36, None).expect("bind");
    let from = Instant::now();
    let _first = TapReader::connect(&socket).expect("connect");
    for _ in 0..500 {
        assert!(matches!(TapReader::connect(&socket), Err(TapError::Busy)));
    }
    drop(p); // joins the thread: every line is written
    let text = String::from_utf8(out.0.lock().expect("the lines").clone()).expect("text");
    let me = format!("(pid {}", std::process::id());
    let lines: Vec<&str> = text.lines().filter(|l| l.contains("frame tap:")).collect();
    assert!(lines[0].contains("reader attached"), "{text}");
    assert!(lines[1].contains("a second reader"), "{text}");
    assert!(lines[..2].iter().all(|l| l.contains(&me)), "{text}");
    // six at once, then one in ten seconds
    let more = from.elapsed().as_secs() / Duration::from_secs(10).as_secs();
    assert!(lines.len() as u64 <= 6 + more, "{} lines", lines.len());
}
