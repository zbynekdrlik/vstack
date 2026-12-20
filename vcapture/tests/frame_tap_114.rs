//! vstack#114: what the capture loop puts into the frame tap, and what it reports about it.
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use camera_box::cambox_video_stats::{
    now_unix_ms, render_json, CamboxVideoCounters, FrameTapWindow, NodeMeta,
};
use camera_box::capture::FrameInfo;
use camera_box::frame_tap_feed::{group_id, takes, window_line, Content, FrameTapFeed};
use camera_box::jxs_link::on_jxs_grid;
use frame_tap::{TapError, TapReader};
use serde_json::Value;
use tempfile::TempDir;
use v4l::FourCC;

const W: u32 = 64;
const H: u32 = 36;

/// A directory of its own per test and the socket in it.
fn socket() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("test directory");
    let path = dir.path().join("frames.sock");
    (dir, path)
}

fn info(fourcc: &[u8; 4], width: u32) -> FrameInfo {
    FrameInfo {
        width,
        height: H,
        fourcc: FourCC::new(fourcc),
        stride: width * 2,
        capture_monotonic_100ns: 987_654_321,
        dequeue_duration_ms: 0.0,
        sequence: 4242,
    }
}

/// The stamp of 60 fps slot `n` in some second.
fn slot(n: i64) -> i64 {
    17_000_000_000_000_000 + n * 10_000_000 / 60
}

/// A feed with an attached reader.
fn attached() -> (TempDir, FrameTapFeed, TapReader) {
    let (dir, path) = socket();
    let mut feed = FrameTapFeed::start(&path, W, H, None);
    let reader = TapReader::connect(&path).expect("connect");
    let end = Instant::now() + Duration::from_secs(5);
    while !feed.take_window().attached {
        assert!(Instant::now() < end, "never attached");
        std::thread::sleep(Duration::from_millis(1));
    }
    (dir, feed, reader)
}

#[test]
fn the_tap_takes_exactly_the_frames_jpeg_xs_does_not() {
    let taken: Vec<i64> = (0..60).filter(|&n| takes(slot(n), 60)).collect();
    assert_eq!(
        taken,
        (1..60).step_by(2).collect::<Vec<_>>(),
        "the odd slots"
    );
    for n in 0..60 {
        assert_ne!(takes(slot(n), 60), on_jxs_grid(slot(n), 60), "slot {n}");
    }
    // genlock off: the emit rate is assumed to be 60
    assert_eq!(takes(slot(1), 0), takes(slot(1), 60));
    // an emit at 30 or less has no other half: both get every frame
    assert!((0..60).step_by(2).all(|n| takes(slot(n), 30)));
    assert!(takes(slot(0), 25));
    assert!(!takes(slot(0), 31));
}

#[test]
fn the_group_is_found_by_its_whole_name() {
    let etc = "root:x:0:\nvideodrome:x:43:\nvideo:x:44:gdm,op\nrender:x:993:\nbad:x:many:\n";
    assert_eq!(group_id(etc, "video"), Some(44));
    assert_eq!(group_id(etc, "root"), Some(0));
    assert_eq!(group_id(etc, "audio"), None);
    assert_eq!(group_id(etc, "bad"), None);
    assert_eq!(group_id("", "video"), None);
}

#[test]
fn an_emitted_frame_reaches_the_reader_with_what_the_capture_knows() {
    let (_dir, mut feed, mut reader) = attached();
    let picture: Vec<u8> = (0..W * H).flat_map(|i| [i as u8, 0x80]).collect();
    let content = Content {
        hash: 0xABCD_EF01_2345_6789,
        repeat: true,
    };
    // slot 2 is JPEG XS'
    feed.offer(&picture, &info(b"YUYV", W), slot(2), 60, content);
    assert!(reader.next(Duration::ZERO).expect("read").is_none());
    feed.offer(&picture, &info(b"YUYV", W), slot(3), 60, content);
    let f = reader
        .next(Duration::from_secs(5))
        .expect("read")
        .expect("a frame");
    assert_eq!(f.info().v4l2_sequence, 4242);
    assert_eq!(f.info().capture_mono_ns, 98_765_432_100, "100 ns to ns");
    assert_eq!(f.info().content_hash, 0xABCD_EF01_2345_6789);
    assert!(f.info().repeat);
    let mut luma = vec![0; (W * H) as usize];
    f.copy_rect(0, 0, W as usize, H as usize, &mut luma)
        .expect("copy");
    assert!(luma.iter().enumerate().all(|(i, &y)| y == i as u8));
}

#[test]
fn a_window_counts_the_copies_and_the_refused_frames_once() {
    let (_dir, mut feed, _reader) = attached();
    let picture = vec![0; (W * 2 * H) as usize];
    let c = Content::default();
    for n in 0..6 {
        feed.offer(&picture, &info(b"YUYV", W), slot(n), 60, c);
    }
    feed.offer(&picture, &info(b"UYVY", W), slot(7), 60, c);
    feed.offer(&picture, &info(b"YUYV", 128), slot(9), 60, c);
    let w = feed.take_window();
    assert!(w.listening && w.attached);
    assert_eq!((w.frames, w.refused), (3, 2));
    assert!(w.copy_us_avg <= w.copy_us_max);
    assert!(w.copy_us_max < 1_000_000, "{w:?}");
    let w = feed.take_window();
    assert_eq!((w.frames, w.refused), (0, 0), "a new window");
    assert_eq!((w.copy_us_avg, w.copy_us_max), (0, 0));
    assert!(w.attached);
}

/// The grabber's real size: a copy of 2 MB takes long enough to be seen in microseconds.
#[test]
fn a_window_measures_its_copies_and_counts_a_short_buffer_as_refused() {
    const W: u32 = 1920;
    const H: u32 = 1080;
    let (_dir, path) = socket();
    let mut feed = FrameTapFeed::start(&path, W, H, None);
    let _reader = TapReader::connect(&path).expect("connect");
    let end = Instant::now() + Duration::from_secs(5);
    while !feed.take_window().attached {
        assert!(Instant::now() < end, "never attached");
        std::thread::sleep(Duration::from_millis(1));
    }
    let picture = vec![0; (W * 2 * H) as usize];
    let frame = FrameInfo {
        height: H,
        ..info(b"YUYV", W)
    };
    let c = Content::default();
    let from = Instant::now();
    for n in [1, 3, 5] {
        feed.offer(&picture, &frame, slot(n), 60, c);
    }
    let all = from.elapsed().as_micros() as u64;
    // what the driver hands out when the transfer broke off
    feed.offer(&picture[..picture.len() - 1], &frame, slot(7), 60, c);
    feed.offer(&[], &frame, slot(9), 60, c);
    let w = feed.take_window();
    assert_eq!((w.frames, w.refused), (3, 2));
    assert!(w.copy_us_avg > 0, "{w:?}");
    assert!(w.copy_us_avg <= w.copy_us_max, "{w:?}");
    assert!(w.copy_us_avg * 3 <= all, "{w:?}, all three took {all} us");
}

#[test]
fn without_a_reader_no_frame_counts() {
    let (_dir, path) = socket();
    let mut feed = FrameTapFeed::start(&path, W, H, None);
    let picture = vec![0; (W * 2 * H) as usize];
    feed.offer(&picture, &info(b"YUYV", W), slot(1), 60, Content::default());
    feed.offer(&picture, &info(b"UYVY", W), slot(1), 60, Content::default());
    assert_eq!(
        feed.take_window(),
        FrameTapWindow {
            listening: true,
            ..Default::default()
        }
    );
}

/// The tap's own thread wakes the reader. Started by a thread on the capture core it must not stay
/// there: behind the capture and the NDI send (both FIFO) it would run late.
#[test]
fn the_taps_thread_leaves_the_core_it_was_started_on() {
    use camera_box::affinity::{current_thread_cores, off_capture_split, pin_current_thread_to};
    let (general, capture, _) = off_capture_split();
    let one = capture.expect("a capture core");
    assert!(pin_current_thread_to(&[one]), "pin to core {one}");
    let (_dir, path) = socket();
    let _feed = FrameTapFeed::start(&path, W, H, None);
    assert_eq!(
        current_thread_cores(),
        Some(vec![one]),
        "the caller stays where it was"
    );
    let end = Instant::now() + Duration::from_secs(5);
    while cores_of_thread("frame-tap") != Some(general.clone()) {
        assert!(
            Instant::now() < end,
            "{:?}, want {general:?}",
            cores_of_thread("frame-tap")
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The cores this process's thread `name` may run on.
fn cores_of_thread(name: &str) -> Option<Vec<usize>> {
    let tasks = std::fs::read_dir("/proc/self/task").expect("the threads");
    let dir = tasks
        .filter_map(|t| Some(t.ok()?.path()))
        .find(|t| std::fs::read_to_string(t.join("comm")).is_ok_and(|c| c.trim() == name))?;
    let status = std::fs::read_to_string(dir.join("status")).ok()?;
    let list = status
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))?;
    let mut cores = Vec::new();
    for range in list.trim().split(',') {
        let (from, to) = range.split_once('-').unwrap_or((range, range));
        cores.extend(from.parse::<usize>().ok()?..=to.parse().ok()?);
    }
    Some(cores)
}

/// The tap is an extra: a socket it cannot make must not stop the capture.
#[test]
fn a_tap_that_cannot_be_made_is_off_and_the_capture_goes_on() {
    let (_dir, path) = socket();
    std::fs::write(&path, b"not a socket").expect("a file in its place");
    let mut feed = FrameTapFeed::start(&path, W, H, None);
    let picture = vec![0; (W * 2 * H) as usize];
    feed.offer(&picture, &info(b"YUYV", W), slot(1), 60, Content::default());
    assert_eq!(feed.take_window(), FrameTapWindow::default());
    assert!(matches!(TapReader::connect(&path), Err(TapError::Io(_))));
}

#[test]
fn the_journal_line_is_there_only_for_a_reader() {
    let mut w = FrameTapWindow {
        listening: true,
        ..Default::default()
    };
    assert_eq!(window_line(&w), None);
    w.attached = true;
    w.frames = 150;
    w.copy_us_avg = 410;
    w.copy_us_max = 655;
    assert_eq!(
        window_line(&w).as_deref(),
        Some("frame tap: frames=150 refused=0 copy_us_avg/max=410/655 attached=1")
    );
    // the window in which the reader left
    w.attached = false;
    assert!(window_line(&w).is_some_and(|l| l.ends_with("attached=0")));
    w.frames = 0;
    w.refused = 1;
    assert!(window_line(&w).is_some_and(|l| l.contains("refused=1")));
}

fn served(c: &CamboxVideoCounters) -> Value {
    let meta = NodeMeta::from_env("cam5", "usb", false);
    render_json(&meta, &c.snapshot(), now_unix_ms())["frame_tap"].clone()
}

#[test]
fn video_json_serves_the_run_totals_and_the_newest_window() {
    let c = CamboxVideoCounters::default();
    assert_eq!(served(&c), Value::Null, "before the first window");
    let window = |frames, attached| FrameTapWindow {
        listening: true,
        attached,
        frames,
        refused: 2,
        copy_us_avg: 400 + frames,
        copy_us_max: 900 - frames,
    };
    c.note_frame_tap(&window(150, true));
    c.note_frame_tap(&window(149, false));
    assert_eq!(
        served(&c),
        serde_json::json!({
            "listening": true,
            "attached": false,
            "frames": 299,
            "refused": 4,
            "copy_us_avg": 549,
            "copy_us_max": 751,
        })
    );
}
