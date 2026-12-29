//! What the log says about a source. The log is of the whole process, so each test has a source of its own name.

#[allow(dead_code, reason = "these tests need only a part of it")]
#[path = "it/common.rs"]
mod common;

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::ensure;
use camera_box_jxs::jxs_recv::ReceiverConfig;
use grid_source::{Arrivals, Arrived, JpegXs, Origin, Source};
use rig_core::slots::Ticks;
use tracing_subscriber::fmt::MakeWriter;

use common::*;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn of_the_process() -> Self {
        static LOG: OnceLock<Log> = OnceLock::new();
        let begin = || {
            let log = Self::default();
            tracing_subscriber::fmt()
                .with_ansi(false)
                .with_writer(log.clone())
                .init();
            log
        };
        LOG.get_or_init(begin).clone()
    }

    fn count(&self, part: &str) -> usize {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        text.lines().filter(|line| line.contains(part)).count()
    }
}

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Log {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

/// Sends until so many pictures more have come.
fn send_more<P: Clone + Send + 'static>(source: &Source<P>, target: &Sender, pictures: u64) {
    let mut ticks = Ticks::new(grid());
    let before = source.traffic().received;
    let end = Instant::now() + Duration::from_secs(20);
    while source.traffic().received < before + pictures {
        assert!(Instant::now() < end, "nothing comes");
        send(target, ticks.wait().slot, 128);
    }
}

type Sender = camera_box_jxs::jxs_send::JxsHandoff;

#[test]
fn how_much_of_a_picture_is_decoded_is_told_once() {
    let log = Log::of_the_process();
    let port = free_port();
    let origin = JpegXs::new(ReceiverConfig::new(port));
    let half = origin.half_size();
    let keep = |_: &Arrived| Ok::<_, String>(());
    let source = Source::start("small", origin, grid(), keep, ending()).unwrap();
    let sender = sender(port, 1);
    let said = || ["half", "all"].map(|part| log.count(&format!("small: {part} of its size")));
    send_more(&source, &sender, 10);
    assert_eq!(said(), [0, 0], "it is as it always was");
    half.set(true);
    send_more(&source, &sender, 10);
    assert_eq!(said(), [1, 0]);
    half.set(false);
    send_more(&source, &sender, 10);
    assert_eq!(said(), [1, 1]);
}

#[test]
fn why_a_picture_is_refused_is_told_once() {
    let log = Log::of_the_process();
    let port = free_port();
    let origin = JpegXs::new(ReceiverConfig::new(port));
    let is_full = Arc::new(AtomicBool::new(true));
    let keep = {
        let is_full = Arc::clone(&is_full);
        move |_: &Arrived| match is_full.load(Ordering::Relaxed) {
            true => Err("no free place"),
            false => Ok(()),
        }
    };
    let source = Source::start("full", origin, grid(), keep, ending()).unwrap();
    let sender = sender(port, 1);
    send_more(&source, &sender, 10);
    is_full.store(false, Ordering::Relaxed);
    send_more(&source, &sender, 10);
    assert_eq!(log.count("full: no free place"), 1);
    assert_eq!(log.count("full: its pictures are taken again"), 1);
}

/// It is found at the third attempt.
struct Late(AtomicU32, JpegXs);

impl Origin for Late {
    fn open(&self, name: &str) -> anyhow::Result<Box<dyn Arrivals>> {
        let attempts = self.0.fetch_add(1, Ordering::Relaxed) + 1;
        ensure!(attempts >= 3, "nobody is there");
        self.1.open(name)
    }

    fn has_to_open(&self) -> bool {
        false
    }

    fn fills_every_slot(&self) -> bool {
        true
    }
}

#[test]
fn why_nothing_comes_is_told_once() {
    let log = Log::of_the_process();
    let port = free_port();
    let origin = Late(AtomicU32::new(0), JpegXs::new(ReceiverConfig::new(port)));
    let keep = |_: &Arrived| Ok::<_, String>(());
    let source = Source::start("late", origin, grid(), keep, ending()).unwrap();
    send_more(&source, &sender(port, 1), 10);
    assert_eq!(log.count("late: nobody is there, it is tried again"), 1);
    assert_eq!(log.count("late: its pictures come again"), 1);
}
