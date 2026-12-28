//! vstack#134: on and off many times leaves no thread and no descriptor behind, with the real parts
//! of the capture side that need no device: the JPEG XS link, the frame tap, the copy workers'
//! thread, the watchdog and the power button's loop. It counts the whole process, so it needs one
//! of its own: `cargo nextest` gives it that, plain `cargo test` does not.

use camera_box::camera_config::{CameraConfig, JxsTarget};
use camera_box::capture_power::{join_all, Ended, PowerSwitch, IDLE_EVERY};
use camera_box::config_api::{ConfigApi, Running};
use camera_box::frame_tap_feed::FrameTapFeed;
use camera_box::jxs_send::{JxsFrame, JxsSender};
use rig_service::PowerState::{Off, On};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn count(dir: &str) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

fn within(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn many_rounds_leave_no_thread_and_no_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let receiver = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let own = CameraConfig {
        version: 1,
        jxs: JxsTarget {
            host: "127.0.0.1".into(),
            port: receiver.local_addr().unwrap().port(),
            name: String::new(),
            resend_hold_ms: 0,
            bpp_max: 4,
        },
        ndi: Default::default(),
        monitor: Default::default(),
    };
    let file = dir.path().join("config.json");
    let running = Running::load(&file, (own, None));
    let config = Arc::new(ConfigApi::new(running, file, None, Arc::default()));
    let socket = dir.path().join("tap.sock").display().to_string();
    let env = JxsSender::env_settings();
    let offered = Arc::new(AtomicU64::new(0));

    let switch = Arc::new(PowerSwitch::new(Off));
    let (s, sent) = (switch.clone(), offered.clone());
    let supervisor = std::thread::spawn(move || {
        s.follow(
            |running| {
                let mut parts = Vec::new();
                let r = running.clone();
                let button = std::thread::spawn(move || {
                    let null = std::os::fd::IntoRawFd::into_raw_fd(
                        std::fs::File::open("/dev/null").unwrap(),
                    );
                    let preview = camera_box::preview_tap::PreviewSwitch::new();
                    let devices = vec![("null".to_string(), null)];
                    camera_box::power_button::run_power_button_loop(devices, preview, r)
                });
                parts.push(("button", button));
                let r = running.clone();
                let watchdog = std::thread::spawn(move || {
                    let emit = camera_box::emit_freeze::EmitLiveness::default();
                    let poll = camera_box::capture_watchdog::POLL;
                    camera_box::capture_watchdog::watch(&r, poll, || 0, &AtomicU64::new(0), &emit);
                });
                parts.push(("watchdog", watchdog));
                let tap = FrameTapFeed::start(&socket, 640, 360, None);
                let env = env.clone();
                let feed = config.attach(|first| {
                    camera_box::jxs_switch::start(
                        first,
                        Box::new(move |to| {
                            JxsSender::start_camera_link(
                                to.target().as_deref(),
                                "CAM3",
                                &env,
                                to.bpp_max,
                                to.resend_hold_ms,
                                (640, 360),
                                || true,
                            )
                        }),
                    )
                })?;
                let picture = vec![0x80u8; 640 * 360 * 2];
                while running.load(Ordering::Relaxed) {
                    feed.offer(&JxsFrame {
                        data: &picture,
                        width: 640,
                        height: 360,
                        stride: 1280,
                        yuyv: true,
                        timecode_100ns: 0,
                        capture_realtime_100ns: 0,
                        emit_fps: 30,
                        signal: None,
                    });
                    sent.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(5));
                }
                drop((tap, feed));
                parts.push(("link", config.detach().expect("attached")));
                let left = join_all(parts, Duration::from_secs(5));
                assert!(left.is_empty(), "{left:?}");
                Ok::<(), std::io::Error>(())
            },
            |_| (),
        )
    });

    let mut buf = [0u8; 9000];
    let mut late = 0;
    let mut round = || {
        while receiver.set_nonblocking(true).is_ok() && receiver.recv(&mut buf).is_ok() {}
        let on = Instant::now();
        switch.set(On).unwrap();
        let before = offered.load(Ordering::Relaxed);
        within("it runs", || offered.load(Ordering::Relaxed) >= before + 10);
        // an on that waits for the next idle look: said soon, not after 20 such rounds
        late += usize::from(on.elapsed() >= IDLE_EVERY / 2);
        assert!(late < 3, "each on waits {:?}", on.elapsed());
        receiver.set_nonblocking(false).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        receiver.recv(&mut buf).expect("the link's picture");
        switch.set(Off).unwrap();
        within("it stopped", || switch.settled());
    };
    round(); // what is made once per process
    std::thread::sleep(Duration::from_millis(500));
    let (threads, files) = (count("/proc/self/task"), count("/proc/self/fd"));
    for _ in 0..20 {
        round();
    }
    within("the threads are gone", || {
        count("/proc/self/task") <= threads
    });
    within("the descriptors are gone", || {
        count("/proc/self/fd") <= files
    });
    switch.close();
    within("the supervisor", || supervisor.is_finished());
    assert_eq!(supervisor.join().unwrap().unwrap(), Ended::Closed);
}
