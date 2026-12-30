//! The computer that runs the tests. CI's has no sensors and no card, dev1 an AMD and a card of NVIDIA.
//! Where NVIDIA's driver is, its library has to be too: without it nobody would say how the card is.

use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use rig_computer::{Computer, Load};

#[test]
fn this_computer_says_how_it_is() {
    let mut computer = Computer::default();
    let mut now = computer.now();
    assert_eq!(now.processor.percent, None);
    let end = Instant::now() + Duration::from_secs(15);
    while now.processor.percent.is_none() {
        assert!(Instant::now() < end, "only {now:?}");
        thread::sleep(Duration::from_millis(20));
        now = computer.now();
    }
    assert!(matches!(now.processor.percent, Some(0..=100)), "{now:?}");
    assert!(matches!(now.memory_percent, Some(1..=100)), "{now:?}");
    if Path::new("/proc/driver/nvidia/version").exists() {
        let is_told = |load: Load| {
            matches!(load.percent, Some(0..=100)) && matches!(load.celsius, Some(10..=110))
        };
        assert!(is_told(now.card), "{now:?}");
    }
}
