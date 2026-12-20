use super::*;
use std::error::Error;
use std::time::Duration;

/// The kernel stamps the grabber's buffers with this clock: the same zero, the same unit.
#[test]
fn the_clock_is_monotonic_in_nanoseconds() {
    let seconds = || {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        t.tv_sec as u64
    };
    let before = seconds();
    let first = monotonic_ns();
    assert!((before..=seconds()).contains(&(first / 1_000_000_000)));
    std::thread::sleep(Duration::from_millis(20));
    let passed = monotonic_ns() - first;
    assert!(
        (20_000_000..5_000_000_000).contains(&passed),
        "{passed} ns for 20 ms"
    );
}

#[test]
fn an_error_says_what_to_do_about_it() {
    let refused = TapError::from(rustix::io::Errno::CONNREFUSED);
    assert!(refused.to_string().contains("refused"), "{refused}");
    assert!(refused.source().is_some());
    let version = TapError::Version {
        publisher: 3,
        reader: 1,
    };
    assert_eq!(
        version.to_string(),
        "frame tap: the publisher has layout version 3, this reader 1"
    );
    assert!(version.source().is_none());
    assert_eq!(
        TapError::NotATap("no header").to_string(),
        "frame tap: not a frame tap: no header"
    );
}
