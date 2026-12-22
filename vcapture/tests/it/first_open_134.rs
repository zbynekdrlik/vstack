//! vstack#134: a card whose first open gives only bad buffers is opened again after a second.

use camera_box::cambox_video_http::Request;
use camera_box::capture_power::{read_state, Busy, Ended, PowerApi, PowerSwitch, FILE_NAME, PATH};
use camera_box::emit_freeze::EmitLiveness;
use camera_box::first_open::{FirstOpen, PAUSES};
use rig_service::PowerState::{Off, On};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MS: u64 = 1_000_000;

/// The first bad buffer of a run at 130 ms, as on cam4.
fn bad_run() -> EmitLiveness {
    let emit = EmitLiveness::default();
    emit.note_corrupted(130 * MS);
    emit
}

#[test]
fn only_bad_buffers_for_a_second_open_the_device_again() {
    let (open, emit) = (FirstOpen::default(), bad_run());
    assert_eq!(open.again(&emit, 130 * MS), None);
    assert_eq!(open.again(&emit, 1129 * MS), None);
    assert_eq!(open.again(&emit, 1130 * MS), Some(1));
}

#[test]
fn a_run_that_gave_a_good_picture_is_left_alone() {
    let (open, emit) = (FirstOpen::default(), bad_run());
    emit.note_emit(200 * MS);
    emit.note_corrupted(300 * MS);
    assert_eq!(open.again(&emit, 10_000 * MS), None);
    assert_eq!(open.again(&EmitLiveness::default(), 10_000 * MS), None);
}

#[test]
fn each_try_waits_longer_and_after_the_third_the_watchdog_has_the_word() {
    let open = FirstOpen::default();
    assert_eq!(open.pause(), Duration::ZERO, "the first run of the process");
    for (n, pause) in (1..).zip(PAUSES) {
        assert_eq!(open.again(&bad_run(), 2000 * MS), Some(n));
        assert_eq!(open.pause(), pause);
    }
    assert_eq!(open.again(&bad_run(), 2000 * MS), None);
    let now = 16_000 * MS;
    assert!(bad_run().check(now, 0.0).is_some(), "the watchdog trips");

    open.forget();
    assert_eq!(open.pause(), Duration::ZERO);
    assert_eq!(open.again(&bad_run(), 2000 * MS), Some(1));
}

fn put(state: &str) -> Request {
    Request {
        method: "PUT".into(),
        path: PATH.into(),
        if_match: None,
        body: format!(r#"{{"state":"{state}"}}"#),
        who: "a test".into(),
    }
}

/// Two runs, the first asks for the next one. Gives the switch's end and how many runs there were.
fn runs(first: impl Fn(&PowerSwitch, &AtomicBool) + Send + 'static) -> (Ended, usize) {
    let switch = Arc::new(PowerSwitch::new(On));
    let count = Arc::new(AtomicUsize::new(0));
    let (s, c) = (switch.clone(), count.clone());
    let supervisor = std::thread::spawn(move || {
        s.follow(
            |running| {
                if c.fetch_add(1, Ordering::SeqCst) == 0 {
                    first(&s, running);
                } else {
                    s.close();
                }
                Ok::<(), std::io::Error>(())
            },
            |_| s.close(),
        )
    });
    let end = Instant::now() + Duration::from_secs(10);
    while !supervisor.is_finished() {
        assert!(Instant::now() < end, "it ends");
        std::thread::sleep(Duration::from_millis(2));
    }
    let ended = supervisor.join().unwrap().unwrap();
    (ended, count.load(Ordering::SeqCst))
}

#[test]
fn a_reopened_run_ends_and_the_next_one_begins() {
    let ended = runs(|switch, running| {
        switch.reopen();
        assert!(!running.load(Ordering::SeqCst), "the run is told to end");
        assert!(!switch.settled());
        assert_eq!(switch.state(), On);
        assert!(switch.stop_left(Duration::from_secs(1)) <= Duration::from_secs(1));
    });
    assert_eq!(ended, (Ended::Closed, 2));
}

#[test]
fn a_run_that_is_switched_off_is_not_opened_again() {
    let ended = runs(|switch, _| {
        switch.set(Off).unwrap();
        switch.reopen();
        assert_eq!(switch.set(On), Err(Busy), "it still stops");
    });
    assert_eq!(ended, (Ended::Closed, 1));
}

/// An off that comes while the device is opened again counts, and it was saved before.
#[test]
fn an_off_during_the_reopening_is_taken() {
    let ended = runs(|switch, _| {
        switch.reopen();
        assert_eq!(switch.set(On), Ok(On));
        assert_eq!(switch.set(Off), Ok(On));
        assert_eq!(switch.set(On), Err(Busy), "that off is carried out first");
    });
    assert_eq!(ended, (Ended::Closed, 1));
}

#[test]
fn the_api_takes_an_off_during_the_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(FILE_NAME);
    let api = PowerApi::load(file.clone(), Arc::default());
    let switch = api.switch().clone();
    let mut status = 0;
    let ended = switch.follow(
        |_| {
            if status != 0 {
                switch.close(); // it was refused, and the next run began
                return Ok::<(), std::io::Error>(());
            }
            switch.reopen();
            status = api.answer(&put("off"), String::new).unwrap().status;
            Ok(())
        },
        |_| switch.close(),
    );
    assert_eq!(ended.unwrap(), Ended::Closed);
    assert_eq!(status, 202);
    assert_eq!(read_state(&file).0, Off);
}

/// A refused change must not be the one the next start reads.
#[test]
fn a_change_refused_while_the_side_stops_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(FILE_NAME);
    let api = PowerApi::load(file.clone(), Arc::default());
    let switch = api.switch().clone();
    let mut answers = Vec::new();
    let ended = switch.follow(
        |_| {
            for state in ["off", "on"] {
                let answer = api.answer(&put(state), String::new).unwrap();
                answers.push((answer.status, read_state(&file).0));
            }
            Ok::<(), std::io::Error>(())
        },
        |_| switch.close(),
    );
    assert_eq!(ended.unwrap(), Ended::Closed);
    assert_eq!(answers, [(202, Off), (409, Off)]);
}

#[test]
fn only_the_run_that_asked_is_followed_by_another() {
    let switch = Arc::new(PowerSwitch::new(On));
    let count = AtomicUsize::new(0);
    let ended = switch.follow(
        |_| {
            if count.fetch_add(1, Ordering::SeqCst) == 0 {
                switch.reopen();
            }
            Ok::<(), std::io::Error>(())
        },
        |_| (),
    );
    assert_eq!(ended.unwrap(), Ended::ByItself);
    assert_eq!(count.load(Ordering::SeqCst), 2);
}
