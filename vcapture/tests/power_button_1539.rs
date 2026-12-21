//! Issue 1539 (the power-button finding of 25.11.2026: every PP cambox `send 0.0 pkt/s` all day):
//! drives the REAL power-button loop `camera_box::power_button::run_power_button_loop` through pipe
//! fds that carry real 24-byte Linux `input_event` structs, and reads the preview switch its double
//! press flips (issue 1501). A single press does nothing here since the in-program intercom and its
//! microphone left the crate (camera-box issue 1566). A pipe stands in for `/dev/input/eventN` (the
//! loop only `read`s 24-byte events from the fd); `/dev/uinput` is root-only, so a virtual input
//! device could not run here or in CI.

use camera_box::power_button::run_power_button_loop;
use camera_box::preview_tap::{PreviewSource, PreviewSwitch};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const KEY_POWER: u16 = 116;

/// One `struct input_event` on x86_64: timeval (16 bytes), type, code, value.
fn event(kind: u16, code: u16, value: i32) -> [u8; 24] {
    let mut b = [0u8; 24];
    b[16..18].copy_from_slice(&kind.to_ne_bytes());
    b[18..20].copy_from_slice(&code.to_ne_bytes());
    b[20..24].copy_from_slice(&value.to_ne_bytes());
    b
}

struct Rig {
    writers: Vec<i32>,
    preview: Arc<PreviewSwitch>,
    running: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Rig {
    /// `n` power-button "devices".
    fn start(n: usize) -> Rig {
        let mut devices = Vec::new();
        let mut writers = Vec::new();
        for i in 0..n {
            let mut fds = [0i32; 2];
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe");
            devices.push((format!("/dev/input/event{}", i + 1), fds[0]));
            writers.push(fds[1]);
        }
        let preview = PreviewSwitch::new();
        let running = Arc::new(AtomicBool::new(true));
        let (p, r) = (Arc::clone(&preview), Arc::clone(&running));
        let thread = std::thread::spawn(move || run_power_button_loop(devices, p, r));
        Rig {
            writers,
            preview,
            running,
            thread: Some(thread),
        }
    }

    fn write(&self, device: usize, events: &[[u8; 24]]) {
        for e in events {
            let n = unsafe { libc::write(self.writers[device], e.as_ptr() as *const _, e.len()) };
            assert_eq!(n, 24, "pipe write");
        }
    }

    /// The events one physical press + release puts on an evdev power-button device.
    fn press(&self, device: usize) {
        self.write(
            device,
            &[
                event(EV_KEY, KEY_POWER, 1),
                event(EV_SYN, 0, 0),
                event(EV_KEY, KEY_POWER, 0),
                event(EV_SYN, 0, 0),
            ],
        );
    }

    /// Waits up to `within` for the preview to show `want`.
    fn wait_preview(&self, want: PreviewSource, within: Duration) -> bool {
        let t = Instant::now();
        while t.elapsed() < within {
            if self.preview.source() == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.preview.source() == want
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        for fd in &self.writers {
            unsafe { libc::close(*fd) };
        }
    }
}

/// The 400 ms double-press window + the 20 ms poll + slack.
const SETTLE: Duration = Duration::from_millis(1500);

/// camera-box issue 1566: a single press changes nothing (it toggled the in-program intercom's
/// microphone, which left the crate); the preview stays on the strih feed.
#[test]
fn a_single_press_changes_nothing_1566() {
    let rig = Rig::start(3);
    rig.press(0);
    std::thread::sleep(SETTLE);
    assert_eq!(
        rig.preview.source(),
        PreviewSource::Strih,
        "a single press never flips the preview"
    );
}

#[test]
fn a_quick_double_press_flips_the_preview_1539() {
    let rig = Rig::start(3);
    rig.press(1);
    std::thread::sleep(Duration::from_millis(150));
    rig.press(1);
    assert!(
        rig.wait_preview(PreviewSource::Local, Duration::from_millis(1000)),
        "double press = preview switch"
    );
    // vstack#119: the second double press shows layout 3, the third the strih feed again
    for want in [PreviewSource::CameraAndInfo, PreviewSource::Strih] {
        std::thread::sleep(Duration::from_millis(600));
        rig.press(1);
        std::thread::sleep(Duration::from_millis(150));
        rig.press(1);
        assert!(
            rig.wait_preview(want, Duration::from_millis(1000)),
            "{want:?}"
        );
    }
}

#[test]
fn autorepeat_and_release_events_alone_never_toggle_1539() {
    let rig = Rig::start(1);
    for _ in 0..2 {
        rig.write(
            0,
            &[
                event(EV_KEY, KEY_POWER, 2),
                event(EV_KEY, KEY_POWER, 0),
                event(EV_SYN, 0, 0),
            ],
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(rig.preview.source(), PreviewSource::Strih);
}

/// One physical press reported by TWO of the box's KEY_POWER devices (the cambox lists two ACPI
/// "Power Button" devices + "Intel HID events") is ONE press, never a preview double.
#[test]
fn one_press_echoed_by_a_second_device_is_no_double_1539() {
    let rig = Rig::start(3);
    rig.press(0);
    rig.press(2);
    std::thread::sleep(SETTLE);
    assert_eq!(
        rig.preview.source(),
        PreviewSource::Strih,
        "an echo on another device is not a double press"
    );
}

/// Presses queued behind other input events (EV_MSC scancodes, EV_SYN) on the same device still
/// reach the classifier promptly: the loop drains every queued event per pass, so a double press
/// behind 60 queued events is still one double press.
#[test]
fn a_double_press_behind_a_queue_of_other_events_still_flips_the_preview_1539() {
    let rig = Rig::start(1);
    let noise: Vec<[u8; 24]> = (0..60).map(|_| event(4, 4, 0x74)).collect();
    rig.write(0, &noise);
    rig.press(0);
    std::thread::sleep(Duration::from_millis(150));
    rig.write(0, &noise);
    rig.press(0);
    assert!(
        rig.wait_preview(PreviewSource::Local, Duration::from_millis(1000)),
        "60 queued events must not split the double press"
    );
}

/// A genuine double press on hardware that echoes EVERY press on a second device is still a double
/// press: the preview flips once.
#[test]
fn a_double_press_whose_presses_are_all_echoed_is_still_a_double_1539() {
    let rig = Rig::start(3);
    rig.press(0);
    rig.press(2);
    std::thread::sleep(Duration::from_millis(150));
    rig.press(0);
    rig.press(2);
    assert!(
        rig.wait_preview(PreviewSource::Local, Duration::from_millis(1000)),
        "echoed double = preview switch"
    );
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        rig.preview.source(),
        PreviewSource::Local,
        "one double, never two (an un-deduplicated echo pair flips it back)"
    );
}

/// The loop runs at all: the fastest proof, a double press seen within the window (the mutation
/// gate's profile leaves out the slower tests above).
#[test]
fn the_loop_sees_a_double_press_1501() {
    let rig = Rig::start(1);
    rig.press(0);
    std::thread::sleep(Duration::from_millis(60));
    rig.press(0);
    assert!(rig.wait_preview(PreviewSource::Local, Duration::from_millis(1000)));
}
