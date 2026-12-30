//! Prints how the computer is, every second: `computer [times]`.

use std::thread;
use std::time::{Duration, Instant};

fn main() {
    tracing_subscriber::fmt().init();
    let times = std::env::args().nth(1).map_or(3, |a| a.parse().unwrap());
    let mut computer = rig_computer::Computer::new();
    for _ in 0..times {
        let start = Instant::now();
        let now = computer.now();
        println!("{now:?} in {:?}", start.elapsed());
        thread::sleep(Duration::from_secs(1));
    }
}
