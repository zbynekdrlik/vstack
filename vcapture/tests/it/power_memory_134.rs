//! vstack#134: a camera that is off gives back the memory its capture side used. It measures the
//! whole process, so it needs one of its own, as `power_cycle_leak_134` does.

use camera_box::capture_power::{Ended, PowerSwitch};
use rig_service::PowerState::{Off, On};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MB: usize = 1 << 20;

fn resident() -> usize {
    let pages = std::fs::read_to_string("/proc/self/statm").unwrap();
    pages.split(' ').nth(1).unwrap().parse::<usize>().unwrap() * 4096
}

/// cam4, 22.12.2026: 57 MB held after the 2nd off, 303 MB after the 34th. The allocator keeps what
/// was freed below a block that is still in use.
#[test]
fn an_off_gives_the_capture_sides_memory_back() {
    let switch = Arc::new(PowerSwitch::new(On));
    let kept = Arc::new(Mutex::new(Vec::new()));
    let (s, k) = (switch.clone(), kept.clone());
    let peak = Arc::new(Mutex::new(0));
    let p = peak.clone();
    let supervisor = std::thread::spawn(move || {
        s.follow(
            |running| {
                let used: Vec<Vec<u8>> = (0..1600).map(|_| vec![1; 64 << 10]).collect();
                k.lock().unwrap().push(vec![1u8; 64]);
                *p.lock().unwrap() = resident();
                camera_box::capture_power::sleep_while(running, Duration::from_secs(20));
                drop(used);
                Ok::<(), std::io::Error>(())
            },
            |_| (),
        )
    });
    let end = Instant::now() + Duration::from_secs(20);
    while *peak.lock().unwrap() == 0 {
        assert!(Instant::now() < end, "it runs");
        std::thread::sleep(Duration::from_millis(5));
    }
    switch.set(Off).unwrap();
    while !switch.settled() {
        assert!(Instant::now() < end, "it stopped");
        std::thread::sleep(Duration::from_millis(5));
    }
    let (peak, off) = (*peak.lock().unwrap(), resident());
    switch.close();
    assert_eq!(supervisor.join().unwrap().unwrap(), Ended::Closed);
    assert_eq!(kept.lock().unwrap().len(), 1);
    assert!(
        off + 90 * MB < peak,
        "on {} MB, off {} MB",
        peak / MB,
        off / MB
    );
}
