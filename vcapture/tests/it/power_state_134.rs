//! vstack#134: a camera switched off over the API (`PUT /api/state`): its capture side stops and
//! comes back, the state outlives a restart, and nothing restarts the capture meanwhile.

use camera_box::cambox_status::{render_route, STATUS_GRACE_MS};
use camera_box::cambox_video_http::{Request, Response};
use camera_box::cambox_video_stats::{
    CamboxVideoCounters, CaptureWindow, CounterSnapshot, FrameTapWindow, NodeMeta,
};
use camera_box::camera_config::{CameraConfig, JxsTarget};
use camera_box::capture_power::{
    join_all, read_state, sleep_while, Busy, Ended, PowerApi, PowerSwitch, FILE_NAME, IDLE_EVERY,
    PATH,
};
use camera_box::capture_watchdog::{judge, watch, Trip};
use camera_box::config_api::{ConfigApi, Running};
use camera_box::emit_freeze::EmitLiveness;
use camera_box::jxs_switch;
use rig_service::PowerState::{self, Off, On};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn within(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The thread's result, which must come soon: a thread that hangs is a failure, never a hung test.
fn ended<T>(what: &str, thread: std::thread::JoinHandle<T>) -> T {
    within(what, || thread.is_finished());
    thread.join().unwrap()
}

fn request(method: &str, body: &str) -> Request {
    Request {
        method: method.into(),
        path: PATH.into(),
        if_match: None,
        body: body.into(),
        who: "10.77.9.1:5000 \"dcontroller\"".into(),
    }
}

fn put(api: &PowerApi, state: &str) -> Response {
    let body = json!({ "state": state }).to_string();
    api.answer(&request("PUT", &body), || {
        json!({ "state": api.now().0 }).to_string()
    })
    .expect("this API's path")
}

fn error_of(r: &Response) -> String {
    let v: Value = serde_json::from_str(&r.body).unwrap();
    v["error"].as_str().expect("an error").to_string()
}

/// A capture side in small: it counts its runs and holds a thread and a file for as long as it runs.
#[derive(Default)]
struct Side {
    starts: AtomicUsize,
    up: AtomicUsize,
    idles: Mutex<Vec<bool>>,
}

/// `switch` followed on its own thread over a [`Side`].
fn follow(
    switch: &Arc<PowerSwitch>,
    side: &Arc<Side>,
) -> std::thread::JoinHandle<Result<Ended, String>> {
    let (switch, side) = (switch.clone(), side.clone());
    std::thread::spawn(move || {
        switch.follow(
            |running| {
                side.starts.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    side.up.fetch_add(1, Ordering::SeqCst),
                    0,
                    "one run at a time"
                );
                let _device = std::fs::File::open("/dev/null").unwrap();
                let r = running.clone();
                let part = std::thread::spawn(move || {
                    while r.load(Ordering::Relaxed) {
                        std::thread::park_timeout(Duration::from_secs(60));
                    }
                });
                while running.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(join_all(vec![("part", part)], Duration::from_secs(5)).is_empty());
                side.up.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            },
            |first| side.idles.lock().unwrap().push(first),
        )
    })
}

#[test]
fn off_stops_the_capture_side_and_on_starts_it_again_any_number_of_times() {
    let dir = tempfile::tempdir().unwrap();
    let api = PowerApi::load(dir.path().join(FILE_NAME), Arc::default());
    let side = Arc::new(Side::default());
    let supervisor = follow(api.switch(), &side);
    let up = || side.up.load(Ordering::SeqCst);
    within("the first run", || up() == 1 && api.switch().settled());
    let mut late = 0;
    for n in 1..=50 {
        let r = put(&api, "off");
        assert_eq!((r.status, r.reason), (202, "Accepted"));
        assert_eq!(
            r.body, r#"{"state":"off"}"#,
            "the state is read back at once"
        );
        within("the side is gone", || api.switch().settled());
        assert_eq!(up(), 0, "settled only once the side has ended");
        assert_eq!(side.starts.load(Ordering::SeqCst), n);
        assert_eq!(put(&api, "off").status, 202, "off again changes nothing");
        let on = Instant::now();
        assert_eq!(put(&api, "on").status, 202);
        within("the side is back", || up() == 1 && api.switch().settled());
        // it waits for the change, not for the next idle look (once is a busy machine)
        late += usize::from(on.elapsed() >= IDLE_EVERY / 2);
        assert!(late < 3, "each on waits {:?}", on.elapsed());
        assert_eq!(put(&api, "on").status, 202);
    }
    assert_eq!(
        side.starts.load(Ordering::SeqCst),
        51,
        "on again starts nothing"
    );
    assert!(!api.switch().closed());
    api.switch().close();
    assert!(api.switch().closed());
    assert_eq!(ended("the supervisor", supervisor), Ok(Ended::Closed));
    assert_eq!(up(), 0);
    let idles = side.idles.lock().unwrap();
    assert!(
        idles.iter().filter(|first| **first).count() <= 50,
        "{idles:?}"
    );
}

#[test]
fn a_box_saved_as_off_never_starts_the_capture_side() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(FILE_NAME);
    let before = PowerApi::load(file.clone(), Arc::default());
    let side = Arc::new(Side::default());
    let supervisor = follow(before.switch(), &side);
    within("it runs", || before.switch().settled());
    assert_eq!(put(&before, "off").status, 202);
    before.switch().close();
    ended("the supervisor", supervisor).unwrap();

    // the next process
    let api = PowerApi::load(file.clone(), Arc::default());
    assert_eq!(api.now().0, Off);
    let side = Arc::new(Side::default());
    let supervisor = follow(api.switch(), &side);
    within("the off began", || !side.idles.lock().unwrap().is_empty());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(side.starts.load(Ordering::SeqCst), 0);
    assert!(api.switch().settled());
    assert_eq!(*side.idles.lock().unwrap(), [true]);
    assert_eq!(put(&api, "on").status, 202);
    within("on starts it", || side.up.load(Ordering::SeqCst) == 1);
    assert_eq!(read_state(&file), (On, None));
    api.switch().close();
    ended("the supervisor", supervisor).unwrap();
}

#[test]
fn a_side_that_ends_by_itself_or_fails_ends_the_following() {
    let switch = PowerSwitch::new(On);
    let runs = AtomicUsize::new(0);
    let ended = switch.follow(
        |_| {
            runs.fetch_add(1, Ordering::SeqCst);
            Ok::<(), String>(())
        },
        |_| (),
    );
    assert_eq!(ended, Ok(Ended::ByItself));
    assert_eq!(runs.load(Ordering::SeqCst), 1, "never started again here");
    let failed = PowerSwitch::new(On).follow(|_| Err("no device"), |_| ());
    assert_eq!(failed, Err("no device"));
}

#[test]
fn a_change_while_the_last_one_still_runs_is_refused_and_nothing_queues() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(FILE_NAME);
    let api = PowerApi::load(file.clone(), Arc::default());
    let (go, hold) = std::sync::mpsc::channel::<()>();
    let switch = api.switch().clone();
    let supervisor = std::thread::spawn(move || {
        switch.follow(
            |running| {
                sleep_while(running, Duration::from_secs(60));
                hold.recv().map_err(|e| e.to_string()) // a device slow to close
            },
            |_| (),
        )
    });
    within("it runs", || api.switch().settled());
    assert_eq!(put(&api, "off").status, 202);
    for to in ["on", "off"] {
        let r = put(&api, to);
        assert_eq!((r.status, r.reason), (409, "Conflict"));
        assert_eq!(error_of(&r), "another change is running; try again");
    }
    assert_eq!(api.switch().set(On), Err(Busy));
    assert_eq!((api.now().0, read_state(&file).0), (Off, Off));
    go.send(()).unwrap();
    within("it stopped", || api.switch().settled());
    assert_eq!(put(&api, "on").status, 202);
    within("it runs again", || api.switch().settled());
    go.send(()).unwrap();
    api.switch().close();
    assert_eq!(ended("the supervisor", supervisor), Ok(Ended::Closed));
}

#[test]
fn a_state_that_cannot_be_saved_is_not_applied_and_the_status_says_so() {
    let dir = tempfile::tempdir().unwrap();
    // the directory of the settings cannot be made: a file is in its place
    let blocked = dir.path().join("vcapture");
    std::fs::write(&blocked, "").unwrap();
    let file = blocked.join(FILE_NAME);
    let api = PowerApi::load(file.clone(), Arc::default());
    let side = Arc::new(Side::default());
    let supervisor = follow(api.switch(), &side);
    within("it runs", || side.up.load(Ordering::SeqCst) == 1);
    let r = put(&api, "off");
    assert_eq!((r.status, r.reason), (500, "Internal Server Error"));
    let e = error_of(&r);
    let start = format!("state not saved to {}: ", file.display());
    assert!(e.starts_with(&start), "{e}");
    let (state, error) = api.now();
    assert_eq!((state, error.as_deref()), (On, Some(e.as_str())));
    assert_eq!(side.up.load(Ordering::SeqCst), 1, "the camera runs on");
    // saved again: the error goes
    std::fs::remove_file(&blocked).unwrap();
    assert_eq!(put(&api, "on").status, 202);
    assert_eq!(api.now(), (On, None));
    api.switch().close();
    ended("the supervisor", supervisor).unwrap();
}

#[test]
fn only_a_put_of_on_or_off_is_taken() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(FILE_NAME);
    let api = PowerApi::load(file.clone(), Arc::default());
    for body in [
        "",
        "{}",
        r#"{"state":"standby"}"#,
        r#"{"state":true}"#,
        "off",
    ] {
        let r = api.answer(&request("PUT", body), String::new).unwrap();
        assert_eq!((r.status, r.reason), (400, "Bad Request"), "{body}");
        assert!(error_of(&r).starts_with("state: "), "{}", r.body);
    }
    assert!(!file.exists(), "a refused body saves nothing");
    assert!(api.answer(&request("GET", ""), String::new).is_none());
    let mut other = request("PUT", r#"{"state":"off"}"#);
    other.path = "/api/config".into();
    assert!(api.answer(&other, String::new).is_none());
}

#[test]
fn a_missing_state_is_on_and_an_unreadable_one_is_on_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(FILE_NAME);
    assert_eq!(read_state(&file), (On, None));
    std::fs::write(&file, r#"{"state":"standby"}"#).unwrap();
    let (state, e) = read_state(&file);
    assert_eq!(state, On);
    let refused = format!("{} refused, running on: state: ", file.display());
    assert!(e.as_deref().unwrap().starts_with(&refused), "{e:?}");
    assert_eq!(PowerApi::load(file.clone(), Arc::default()).now(), (On, e));
    // a directory in its place: not read at all
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let (state, e) = read_state(&file);
    assert_eq!(state, On);
    let unread = format!("{} not read, running on: ", file.display());
    assert!(e.unwrap().starts_with(&unread));
}

/// `/dev/shm` is a tmpfs on every Linux: an off saved there is gone after a reboot.
#[test]
fn an_off_kept_in_memory_only_warns_and_an_on_does_not() {
    let dir = tempfile::tempdir_in("/dev/shm").unwrap();
    let file = dir.path().join(FILE_NAME);
    std::fs::write(&file, r#"{"state":"off"}"#).unwrap();
    let (state, warning) = read_state(&file);
    assert!(state == Off && warning.is_some(), "{warning:?}");
    std::fs::write(&file, r#"{"state":"on"}"#).unwrap();
    assert_eq!(read_state(&file), (On, None));
}

fn meta() -> NodeMeta {
    NodeMeta {
        node: "cam3".into(),
        ndi_name: "CAM3 (usb)".into(),
        jxs_target: Some("strih.lan:7003".into()),
        jxs_target_name: None,
        run_start_unix_ms: 1_795_142_950_000,
        run_id: None,
        version: "1.9.25".into(),
    }
}

fn status(s: &CounterSnapshot, power: (PowerState, Option<&str>)) -> Value {
    let none = Path::new("/nonexistent/machine.json");
    let body = render_route("/api/status", &meta(), s, 0, none, None, power).unwrap();
    serde_json::from_str(&body).unwrap()
}

#[test]
fn an_off_camera_is_ok_without_a_link_and_a_bad_state_file_warns() {
    // hours after the last window: on, this is a stopped capture
    let s = CounterSnapshot {
        now_mono_ms: 10_000_000,
        window_mono_ms: Some(1_000),
        ..Default::default()
    };
    let on = status(&s, (On, None));
    assert_eq!((&on["state"], &on["health"]), (&json!("on"), &json!("bad")));
    assert_eq!(on["links"].as_array().unwrap().len(), 1);
    let off = status(&s, (Off, None));
    assert_eq!(off["state"], "off");
    assert_eq!(off["switchable"], true);
    assert_eq!(
        (&off["health"], &off["problems"]),
        (&json!("ok"), &json!([]))
    );
    assert_eq!(
        (&off["links"], &off["state_error"]),
        (&json!([]), &Value::Null)
    );
    let off = status(&s, (Off, Some("not kept")));
    assert_eq!(
        (&off["health"], &off["state_error"]),
        (&json!("warn"), &json!("not kept"))
    );
    assert_eq!(off["problems"], json!(["on/off state: not kept"]));
}

#[test]
fn a_camera_switched_on_again_has_the_start_grace_anew() {
    let mut s = CounterSnapshot {
        now_mono_ms: 10_000_000,
        capture_since_mono_ms: 10_000_000 - STATUS_GRACE_MS,
        jxs_since_mono_ms: 10_000_000 - STATUS_GRACE_MS,
        ..Default::default()
    };
    assert_eq!(status(&s, (On, None))["health"], "warn", "starting");
    s.now_mono_ms += 1;
    let v = status(&s, (On, None));
    assert_eq!(v["health"], "bad");
    assert!(v["problems"][0].as_str().unwrap().contains("15 s"), "{v}");
    // a first window under the rate is bad only after the grace, too
    s.window_mono_ms = Some(s.now_mono_ms);
    (s.capture_fps_milli, s.window_fps_milli) = (Some(60_000), Some(10_000));
    assert_eq!(status(&s, (On, None))["health"], "bad");
    s.capture_since_mono_ms += 1;
    assert_eq!(status(&s, (On, None))["health"], "warn");
}

#[test]
fn off_clears_what_described_the_capture_and_keeps_the_totals() {
    let c = CamboxVideoCounters::default();
    let window = |dropped| CaptureWindow {
        captured: 300,
        sent: 300,
        capture_dropped_total: dropped,
        corrupted_total: 2,
        ..Default::default()
    };
    let run = |dropped| {
        c.note_capture_started();
        c.note_capture_format(1920, 1080, 60, 1);
        c.note_capture_window(&window(dropped));
        c.note_capture_clock(4, Some(7.0));
        c.note_camera_rate(true);
        c.note_frame_tap(&FrameTapWindow {
            listening: true,
            attached: true,
            frames: 10,
            refused: 3,
            copy_us_max: 9,
            ..Default::default()
        });
        c.snapshot()
    };
    let on = run(5);
    assert_eq!((on.capture_frames, on.capture_dropped), (300, 5));
    assert!(on.camera_rate_wrong);
    std::thread::sleep(Duration::from_millis(5));
    c.note_capture_stopped();
    let off = c.snapshot();
    assert_eq!(
        (off.capture_width, off.capture_height, off.capture_fps_milli),
        (None, None, None)
    );
    assert_eq!(
        (off.window_mono_ms, off.window_at_ms, off.window_fps_milli),
        (None, None, None)
    );
    assert_eq!(
        (off.window_captured, off.window_sent, off.window_luma_p99),
        (None, None, None)
    );
    assert_eq!(off.source_rate_ppm_milli, None);
    assert!(!off.camera_rate_wrong);
    let tap = off.frame_tap.unwrap();
    assert_eq!(
        (tap.listening, tap.attached, tap.frames, tap.copy_us_max),
        (false, false, 10, 0)
    );
    assert_eq!(tap.refused, 3);
    let totals = |s: &CounterSnapshot| {
        [
            s.capture_frames,
            s.capture_dropped,
            s.capture_corrupted,
            s.capture_gap_pictures,
        ]
    };
    assert_eq!(totals(&off), [300, 5, 2, 4]);
    // the device counts from 0 again, the totals go on
    let again = run(1);
    assert_eq!(totals(&again), [600, 6, 4, 8]);
    assert!(again.capture_since_mono_ms > on.capture_since_mono_ms);
    assert!(again.jxs_since_mono_ms >= again.capture_since_mono_ms);
}

const S: u64 = 1_000_000_000;

#[test]
fn the_watchdog_finds_a_wedge_first_and_a_frozen_output_second() {
    let emit = EmitLiveness::default();
    assert_eq!(judge(20 * S, 0, &emit), None, "still starting");
    emit.note_emit(S);
    let wedged = judge(100 * S, 0, &emit).unwrap();
    assert_eq!((wedged, wedged.exit_code()), (Trip::Wedged(100.0), 79));
    assert!(wedged.message().contains("100"), "{}", wedged.message());
    let frozen = judge(100 * S, 99 * S, &emit).unwrap();
    assert_eq!(frozen.exit_code(), 81);
    assert!(matches!(frozen, Trip::EmitFrozen(trip, s) if !trip.never_emitted && s == 1.0));
    assert!(frozen.message().contains("99"), "{}", frozen.message());
}

/// The run stopped: its heartbeats stand still for good, and the watchdog restarts nothing.
#[test]
fn the_watchdog_restarts_nothing_while_the_camera_is_off() {
    let (emit, progress) = (EmitLiveness::default(), AtomicU64::new(0));
    emit.note_emit(1);
    let hour = || 3_600 * S;
    let on = AtomicBool::new(true);
    let trip = watch(&on, Duration::from_millis(1), hour, &progress, &emit);
    assert!(matches!(trip, Some(Trip::Wedged(_))), "{trip:?}");
    let off = AtomicBool::new(false);
    assert_eq!(
        watch(&off, Duration::from_millis(1), hour, &progress, &emit),
        None
    );
    // switched off while it waits for its next look
    let running = Arc::new(AtomicBool::new(true));
    let (r, found) = (running.clone(), Arc::new(Mutex::new(None)));
    let f = found.clone();
    let thread = std::thread::spawn(move || {
        let (emit, progress) = (EmitLiveness::default(), AtomicU64::new(0));
        *f.lock().unwrap() = watch(&r, Duration::from_secs(60), hour, &progress, &emit);
    });
    running.store(false, Ordering::Relaxed);
    assert!(join_all(vec![("watchdog", thread)], Duration::from_secs(5)).is_empty());
    assert_eq!(*found.lock().unwrap(), None);
}

#[test]
fn a_thread_that_does_not_end_is_named_within_the_limit() {
    let (go, hold) = std::sync::mpsc::channel::<()>();
    let stuck = std::thread::spawn(move || {
        let _ = hold.recv();
    });
    let parts = vec![
        ("dequeue", stuck),
        ("panicked", std::thread::spawn(|| panic!("on purpose"))),
        ("fine", std::thread::spawn(|| ())),
    ];
    let start = Instant::now();
    assert_eq!(join_all(parts, Duration::from_millis(100)), ["dequeue"]);
    assert!(start.elapsed() < Duration::from_secs(5));
    drop(go);
}

#[test]
fn a_wait_ends_with_its_time_or_with_the_run() {
    let start = Instant::now();
    sleep_while(&AtomicBool::new(true), Duration::from_millis(150));
    assert!(start.elapsed() >= Duration::from_millis(150));
    sleep_while(&AtomicBool::new(false), Duration::from_secs(60));
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn waiting_for_a_grabber_ends_when_the_camera_is_switched_off() {
    let running = AtomicBool::new(true);
    let probes = AtomicUsize::new(0);
    let got = camera_box::no_device::wait_for_capture_device(
        || {
            probes.fetch_add(1, Ordering::SeqCst);
            None
        },
        |_| running.store(false, Ordering::Relaxed),
        || running.load(Ordering::Relaxed),
    );
    assert_eq!((got, probes.load(Ordering::SeqCst)), (None, 1));
}

#[test]
fn a_config_set_while_off_is_saved_and_applies_at_the_next_on() {
    let config = |host: &str| CameraConfig {
        version: 1,
        jxs: JxsTarget {
            host: host.into(),
            port: 7003,
            name: "strih-snv".into(),
            resend_hold_ms: 27,
            bpp_max: 8,
        },
        ndi: Default::default(),
        monitor: Default::default(),
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    let running = Running::load(&file, (config("first"), None));
    let api = ConfigApi::new(running, file.clone(), None, Arc::default());
    let started: Arc<Mutex<Vec<String>>> = Arc::default();
    let attach = |late: Option<&str>| {
        api.attach(|first| {
            if let Some(host) = late {
                assert_eq!(set(&api, &config(host)), 200); // while the link starts
            }
            let started = started.clone();
            jxs_switch::start(
                first,
                Box::new(move |to| {
                    started.lock().unwrap().push(to.host.clone());
                    None
                }),
            )
        })
        .unwrap()
    };
    fn set(api: &ConfigApi, c: &CameraConfig) -> u16 {
        let mut r = request("PUT", &c.to_json());
        r.path = "/api/config".into();
        api.answer(&r).unwrap().status
    }
    let starts = |want: &[&str]| within("the links", || *started.lock().unwrap() == want);
    let feed = attach(None);
    starts(&["first"]);
    assert_eq!(set(&api, &config("second")), 200);
    starts(&["first", "second"]);
    // off
    drop(feed);
    api.detach();
    assert_eq!(set(&api, &config("third")), 200);
    assert_eq!(api.running().config, config("third"));
    assert!(std::fs::read_to_string(&file).unwrap().contains("third"));
    std::thread::sleep(Duration::from_millis(50));
    starts(&["first", "second"]);
    // on
    let feed = attach(None);
    starts(&["first", "second", "third"]);
    drop(feed);
    api.detach();
    // set in the moment the link starts: applied too
    let _feed = attach(Some("fourth"));
    starts(&["first", "second", "third", "third", "fourth"]);
}

/// The answer to `on` counts the start grace from this on, not from the last run's start.
#[test]
fn the_answer_to_on_says_starting() {
    let dir = tempfile::tempdir().unwrap();
    let counters = Arc::new(CamboxVideoCounters::default());
    let file = dir.path().join(FILE_NAME);
    std::fs::write(&file, r#"{"state":"off"}"#).unwrap();
    let api = PowerApi::load(file, counters.clone());
    std::thread::sleep(Duration::from_millis(30));
    let since = || counters.snapshot().capture_since_mono_ms;
    assert_eq!(put(&api, "off").status, 202);
    assert_eq!(since(), 0, "off again is no start");
    let mut seen = 0;
    let r = api.answer(&request("PUT", r#"{"state":"on"}"#), || {
        seen = since();
        String::new()
    });
    assert_eq!(r.unwrap().status, 202);
    assert!(seen >= 30, "noted before the status is rendered: {seen}");
    let supervisor = follow(api.switch(), &Arc::new(Side::default()));
    within("it runs", || api.switch().settled());
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(put(&api, "on").status, 202);
    assert_eq!(since(), seen, "on again is no start");
    api.switch().close();
    ended("the supervisor", supervisor).unwrap();
}

/// The limit runs from the off, also while the run hangs before its joins.
#[test]
fn a_stop_that_takes_too_long_is_found_from_the_off() {
    let limit = Duration::from_millis(200);
    let long = Duration::from_secs(3600);
    let switch = Arc::new(PowerSwitch::new(On));
    let (go, hold) = std::sync::mpsc::channel::<()>();
    let s = switch.clone();
    let supervisor = std::thread::spawn(move || {
        // a device that does not open: the run never looks at its flag
        s.follow(|_| hold.recv().map_err(|e| e.to_string()), |_| ())
    });
    within("it runs", || switch.settled());
    assert_eq!(switch.stop_left(long), long, "nothing stops");
    let s = switch.clone();
    let guard = std::thread::spawn(move || (s.wait_overdue(limit), Instant::now()));
    std::thread::sleep(limit * 2);
    assert!(!guard.is_finished(), "a run is no stop");
    let off = Instant::now();
    switch.set(Off).unwrap();
    let (overdue, at) = ended("the guard", guard);
    assert!(overdue && at - off >= limit, "{:?}", at - off);
    assert_eq!(switch.stop_left(limit), Duration::ZERO);
    let left = switch.stop_left(long);
    assert!(left <= long - limit && left > long / 2, "{left:?}");
    // it ends after all: the next stop has the whole limit
    go.send(()).unwrap();
    within("it stopped", || switch.settled());
    assert_eq!(switch.stop_left(limit), limit);
    // a stop in time is none, and the closed switch lets the guard go
    let s = switch.clone();
    let guard = std::thread::spawn(move || s.wait_overdue(Duration::from_secs(60)));
    switch.set(On).unwrap();
    within("it runs again", || switch.settled());
    switch.close();
    go.send(()).unwrap();
    assert_eq!(ended("the supervisor", supervisor), Ok(Ended::Closed));
    assert!(!ended("the guard", guard));
}

/// An off camera has no run, and the guard still waits for the next stop; only a close ends it.
#[test]
fn the_guard_of_an_off_camera_stays() {
    let switch = Arc::new(PowerSwitch::new(Off));
    let s = switch.clone();
    let guard = std::thread::spawn(move || s.wait_overdue(Duration::ZERO));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!guard.is_finished(), "nothing was closed");
    switch.close();
    assert!(!ended("the guard", guard), "nothing ran");
}

/// A link's thread that hangs (here a name lookup) counts as a part that still runs, also when a
/// config change took that link away long before the off.
#[cfg(feature = "jxs")]
#[test]
fn a_jpeg_xs_thread_that_hangs_is_a_part_that_still_runs() {
    use camera_box::jxs_send::{BppMode, JxsSender, SenderOptions};
    let target = |host: &str| JxsTarget {
        host: host.into(),
        port: 7003,
        name: String::new(),
        resend_hold_ms: 0,
        bpp_max: 4,
    };
    for changed in [false, true] {
        let (go, lookup) = std::sync::mpsc::channel::<()>();
        let (looking, looks) = std::sync::mpsc::channel::<()>();
        let slow = Mutex::new(Some((lookup, looking)));
        let (switch, feed) = jxs_switch::start(
            &target("slow"),
            Box::new(move |to| {
                let (lookup, looking) = slow.lock().unwrap().take()?;
                let mut first = true;
                JxsSender::start_retrying(
                    to.target().as_deref(),
                    "CAM3",
                    SenderOptions::new(BppMode::Fixed(4), None),
                    || true,
                    move |_: &str| {
                        if !std::mem::take(&mut first) {
                            looking.send(()).unwrap();
                            let _ = lookup.recv();
                        }
                        Err(std::io::Error::from_raw_os_error(libc::ENETUNREACH))
                    },
                    Duration::from_millis(5),
                )
            }),
        )
        .unwrap();
        looks.recv_timeout(Duration::from_secs(10)).unwrap();
        if changed {
            switch.change(&target(""), || ());
            // the next change closes no link, and the one that hangs is not forgotten over it
            switch.change(&target("none"), || ());
        }
        drop(feed);
        let link = switch.close();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!link.is_finished(), "changed: {changed}");
        go.send(()).unwrap();
        assert!(join_all(vec![("link", link)], Duration::from_secs(10)).is_empty());
    }
}

/// The program's own wiring, which no test can run (it needs the devices).
#[test]
fn the_program_starts_the_capture_side_only_through_the_switch() {
    let main = include_str!("../../src/main.rs");
    let one = |what: &str| {
        assert_eq!(main.matches(what).count(), 1, "{what}");
        main.find(what).unwrap()
    };
    let load = one("capture_power::PowerApi::load(");
    let api = one("cambox_video_http::start_from_env(");
    let follow = one("side.power.follow(");
    assert!(
        load < api && api < follow,
        "the API is up before the capture side"
    );
    one("|running| side.run(running)");
    one(".wait_overdue(STOP_LIMIT");
    one("self.power.stop_left(STOP_LIMIT)");
    one("run_capture_loop(self, running, &mut started)");
    assert!(follow < one("VideoCapture::open_with_controls("));
    assert!(follow < one("NdiSender::with_library("));
    one("install_preview_toggle_signal()");
    one("camera_box::capture_power::STOP_STUCK_EXIT_CODE");
    // nothing opens after an off that came while the device opened or the name was looked up
    let asked = one("if ndi_on_at_start {");
    let gone = main[..asked]
        .rfind("return Ok(()); // switched off")
        .unwrap();
    assert!(one("JxsSender::start_camera_link(") < gone);
    // vstack#154: a library that cannot be used costs the camera its NDI and nothing else
    let start = one(".follow_ndi_output(&mut ndi_output, &open_ndi)");
    assert!(asked < start && !main.contains("open_ndi()?"));
    // vstack#173: the thread that sends NDI looks before each frame whether it sends at all, in burn
    // mode as in production
    let output = one("config_api.follow_ndi_output(output, open)");
    let burning = one("burn_config.follow_ndi_output(&mut burn_output, open)");
    assert!(start < burning && burning < output && output < one("sender.maybe_reannounce()"));
}
