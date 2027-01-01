//! A whole stream, with `stand-in` in the place of NDI.

use ndi_stream::{Frame, NdiError, Stream};
use std::env::consts::{DLL_PREFIX, DLL_SUFFIX};
use std::fs::File;
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn stand_in() -> PathBuf {
    let name = format!("{DLL_PREFIX}ndi_stand_in{DLL_SUFFIX}");
    std::env::current_exe().unwrap().with_file_name(name)
}

/// One test at a time, as long as this lives: a port that another one gives back while a stream opens
/// would go to that stream.
fn alone() -> File {
    let file = std::env::temp_dir().join("ndi-stream-tests.lock");
    let file = File::create(&file).or_else(|_| File::open(&file)).unwrap();
    file.lock().unwrap();
    file
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, text: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(text)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What `of` gives, and the lines that the library told meanwhile.
fn told<T>(of: impl FnOnce() -> T) -> (T, Vec<String>) {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .with_level(false)
        .with_writer(move || writer.clone());
    let got = tracing::subscriber::with_default(subscriber.finish(), of);
    let lines = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    (got, lines.lines().map(str::to_string).collect())
}

fn is_free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok()
}

#[test]
fn the_library_gets_the_picture_as_it_is() {
    let _alone = alone();
    let (stream, lines) = told(|| Stream::open("TXT", None, 50, Some(&stand_in())).unwrap());
    let opened = lines.last().unwrap();
    assert!(opened.starts_with("TXT at "), "{lines:?}");
    let rest = ", clocks [false, false], in its turn: true";
    assert!(opened.ends_with(rest), "{lines:?}");
    assert_eq!(stream.receivers(), 2);
    assert!(stream.runtime().contains("6.0.0.0"), "{}", stream.runtime());

    // Two rows of two points, each with four bytes behind it that nobody shall see.
    let rgba: Vec<u8> = (0..24).collect();
    let frame = |solid| Frame {
        width: 2,
        height: 2,
        stride: 12,
        rgba: &rgba,
        solid,
    };
    let (sent, lines) =
        told(|| [true, false].map(|solid| stream.send(frame(solid)).map_err(|e| e.to_string())));
    assert_eq!(sent, [Ok(()), Ok(())]);
    let what = |points| {
        let rows = "[[0, 1, 2, 3, 4, 5, 6, 7], [12, 13, 14, 15, 16, 17, 18, 19]]";
        format!("TXT: 2 x 2 {points}, 50 / 1 a second, kind 1, {rows}")
    };
    assert_eq!(lines, [what("RGBX"), what("RGBA")]);

    let short = Frame {
        rgba: &rgba[..12],
        ..frame(true)
    };
    let (sent, lines) = told(|| stream.send(short));
    assert!(matches!(sent, Err(NdiError::Send(_))), "{sent:?}");
    assert!(lines.is_empty(), "nothing of it goes out: {lines:?}");

    let ((), lines) = told(|| drop(stream));
    assert_eq!(lines, ["TXT ends"]);
}

#[test]
fn a_source_is_at_its_port_or_at_the_next_one() {
    let _alone = alone();
    // Far enough up for the sources of this computer, if it has any.
    let mut places = (6001..6060).step_by(2);
    let port = places.find(|&p| is_free(p) && is_free(p + 1)).unwrap();
    let opened = |name| {
        let start = Instant::now();
        let (stream, lines) =
            told(|| Stream::open(name, Some(port), 60, Some(&stand_in())).unwrap());
        // It would wait so long for itself if it took its turn twice.
        assert!(start.elapsed() < Duration::from_secs(1));
        let warned = lines
            .iter()
            .any(|line| line.contains("somebody else holds"));
        let at = lines.last().unwrap().split(',').next().unwrap();
        (stream, at.to_string(), warned)
    };
    let (first, at, warned) = opened("TXT");
    assert_eq!((at, warned), (format!("TXT at {port}"), false));
    let (_second, at, warned) = opened("BG");
    assert_eq!((at, warned), (format!("BG at {}", port + 1), true));
    drop(first);
    let (_again, at, warned) = opened("TXT");
    assert_eq!((at, warned), (format!("TXT at {port}"), false));
}

#[test]
fn a_source_that_cannot_be_made_is_an_error_with_its_name() {
    let _alone = alone();
    let error = Stream::open("NONE", None, 60, Some(&stand_in()));
    let error = error.err().unwrap();
    assert!(matches!(error, NdiError::Open { .. }));
    assert!(error.to_string().contains("\"NONE\""), "{error}");
}
