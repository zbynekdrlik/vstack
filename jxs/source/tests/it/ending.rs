use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use grid_source::Ending;

#[test]
fn the_end_is_told_to_all_and_a_thread_that_hangs_is_left_alone() {
    let ending = Ending::new(Duration::from_millis(300));
    assert!(!ending.is_told());
    let (hold, held) = mpsc::channel::<()>();
    let hangs = thread::spawn(move || {
        // It ends by itself, so that a wait without an end is seen as one.
        let _ = held.recv_timeout(Duration::from_secs(20));
    });
    let begun = Instant::now();
    ending.wait(hangs);
    assert!(ending.is_told());
    let waited = begun.elapsed();
    let expected = Duration::from_millis(300)..Duration::from_secs(10);
    assert!(expected.contains(&waited), "{waited:?}");
    // The time counts from the first word, so the next one that hangs costs nothing more.
    let next = thread::spawn(|| thread::sleep(Duration::from_secs(60)));
    let begun = Instant::now();
    ending.wait(next);
    assert!(begun.elapsed() < Duration::from_millis(200));
    drop(hold);
}

#[test]
fn a_thread_that_ends_is_not_waited_for_any_longer() {
    let ending = Ending::new(Duration::from_secs(60));
    let begun = Instant::now();
    ending.wait(thread::spawn(|| thread::sleep(Duration::from_millis(50))));
    let waited = begun.elapsed();
    assert!(
        (Duration::from_millis(50)..Duration::from_secs(30)).contains(&waited),
        "{waited:?}"
    );
    ending.wait(thread::spawn(|| panic!("this is in the log already")));
}
