//! What only shows with a shorter limit for the answer. The rest is in `tests/share.rs`.

use super::*;
use crate::server::listen_on;

/// A writer that is stopped still has its socket: connecting works, the answer never comes. A
/// reader that draws a screen must get its time back meanwhile.
#[test]
fn a_writer_that_does_not_answer_takes_no_more_than_the_callers_time() {
    let dir = tempfile::tempdir().expect("test directory");
    let name = ShareName::under(dir.path(), "a/b").expect("a name");
    let _silent = listen_on(name.socket(), None).expect("listen");
    let mut share = Reconnecting::new(name, Duration::from_secs(60));
    share.answer_within = Duration::from_millis(300);
    let from = Instant::now();
    assert!(matches!(
        share.wait(Duration::from_millis(20)),
        Event::Quiet
    ));
    let took = from.elapsed();
    assert!(took >= Duration::from_millis(20), "{took:?}");
    assert!(took < Duration::from_millis(250), "{took:?}");
    assert!(share.reader().is_none());
    assert!(matches!(
        share.wait(Duration::from_secs(60)),
        Event::Down(ShareError::NoAnswer)
    ));
    let took = from.elapsed();
    assert!(took >= Duration::from_millis(300), "{took:?}");
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn a_pause_without_end_is_an_hour() {
    let name = ShareName::new("a/b").expect("a name");
    let share = Reconnecting::new(name, Duration::MAX);
    assert_eq!(share.pause, Duration::from_secs(3600));
}

/// The attempt after giving a connection up waits for the pause: at once, a program that cannot
/// open the pictures would ask the writer without end.
#[test]
fn giving_a_connection_up_waits_for_the_pause() {
    let dir = tempfile::tempdir().expect("test directory");
    let name = ShareName::under(dir.path(), "a/b").expect("a name");
    let mut share = Reconnecting::new(name, Duration::from_secs(60));
    share.connect_again();
    // there is no writer: an attempt would be `Down`
    let event = share.wait(Duration::from_millis(20));
    assert!(matches!(event, Event::Quiet), "{event:?}");
}
