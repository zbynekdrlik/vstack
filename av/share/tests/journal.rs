//! What a share writes to the journal. A test binary of its own: the subscriber is process-wide,
//! because the lines come from the socket's thread.
#![cfg(target_os = "linux")]

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use card_share::{Handout, PixelFormat, ShareName, ShareReader, ShareSpec, ShareWriter};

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

/// A reader that comes and goes in a tight loop: the journal names who came and stays short.
#[test]
fn a_storm_of_readers_is_named_and_does_not_fill_the_journal() {
    let out = Captured::default();
    let writer = out.clone();
    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .init();
    let dir = tempfile::tempdir().expect("test directory");
    let name = ShareName::under(dir.path(), "a/b").expect("a name");
    let spec = ShareSpec {
        width: 64,
        height: 36,
        format: PixelFormat::Yuv444,
        slots: 3,
    };
    let w = ShareWriter::bind(&name, &spec, Handout::default(), None).expect("bind");
    let from = Instant::now();
    for _ in 0..300 {
        ShareReader::connect(&name).expect("connect");
    }
    drop(w); // joins the thread: every line is written
    let text = String::from_utf8(out.0.lock().expect("the lines").clone()).expect("text");
    let lines: Vec<&str> = text.lines().filter(|l| l.contains("card share:")).collect();
    let me = format!("reader 1 (pid {} uid ", std::process::id());
    assert!(lines[0].contains(&me), "{text}");
    assert!(text.contains("a reader is gone, "), "{text}");
    // six at once, then one in ten seconds
    let more = from.elapsed().as_secs() / 10;
    assert!(lines.len() as u64 <= 6 + more, "{} lines", lines.len());
}
