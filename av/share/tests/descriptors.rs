//! A writer whose process has no descriptor left. A test binary of its own: the limit is the
//! process's.
#![cfg(target_os = "linux")]

use std::fs::File;
use std::time::{Duration, Instant};

use card_share::{
    Handout, PictureInfo, PixelFormat, ShareName, ShareReader, ShareSpec, ShareWriter,
};
use rustix::net::{connect, socket_with, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};

/// The connection that cannot be taken waits; those that are there get each picture as before.
#[test]
fn a_connection_that_cannot_be_taken_does_not_slow_the_others() {
    let dir = tempfile::tempdir().expect("test directory");
    let name = ShareName::under(dir.path(), "a/b").expect("a name");
    let spec = ShareSpec {
        width: 64,
        height: 36,
        format: PixelFormat::Rgba,
        slots: 3,
    };
    let mut w = ShareWriter::bind(&name, &spec, Handout::default(), None).expect("bind");
    let mut r = ShareReader::connect(&name).expect("connect");
    let kind = (AddressFamily::UNIX, SocketType::SEQPACKET);
    let late = socket_with(kind.0, kind.1, SocketFlags::CLOEXEC, None).expect("socket");
    let hard = getrlimit(Resource::Nofile).maximum;
    let limit = Rlimit {
        current: Some(64),
        maximum: hard,
    };
    setrlimit(Resource::Nofile, limit).expect("a small limit");
    let mut all = Vec::new();
    while let Ok(f) = File::open("/dev/null") {
        all.push(f);
    }
    let address = SocketAddrUnix::new(name.socket()).expect("address");
    connect(&late, &address).expect("it waits in the queue");

    let from = Instant::now();
    for n in 1..=50 {
        let slot = w.begin();
        let info = PictureInfo {
            grid_ns: 0,
            timeline_value: n,
        };
        w.commit(slot, info).expect("commit");
        assert!(r.wait(Duration::from_secs(5)).expect("wait"), "picture {n}");
    }
    let took = from.elapsed();
    // 100 ms for each would be 5 s
    assert!(took < Duration::from_secs(2), "{took:?} for 50 pictures");
    assert_eq!(w.readers(), 1);

    // nor does the thread turn on it all the time
    let used = || {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    };
    let before = used();
    std::thread::sleep(Duration::from_millis(500));
    let took = used() - before;
    assert!(took < Duration::from_millis(100), "{took:?} of the CPU");

    drop(all);
    let end = Instant::now() + Duration::from_secs(5);
    while w.readers() < 2 {
        assert!(Instant::now() < end, "the one that waited is never taken");
        std::thread::sleep(Duration::from_millis(5));
    }
}
