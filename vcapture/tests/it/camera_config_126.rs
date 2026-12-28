//! vstack#126: dcontroller sets where a camera sends its JPEG XS picture (`/api/config` on `:8896`):
//! saved first, applied to the running link, read back in the status.

use av_ndi::library::NdiLibrary as Library;
use camera_box::cambox_video_http::{serve_api, Request};
use camera_box::cambox_video_stats::{
    render_json, CamboxVideoCounters, CounterSnapshot, JxsWindow, NodeMeta,
};
use camera_box::camera_config::{schema, CameraConfig, JxsTarget, MonitorSettings, NdiSettings};
use camera_box::config_api::{save, ConfigApi, Running};
use camera_box::jxs_switch::{self, JxsFeed};
use camera_box::ndi_output::NdiOutput;
use camera_box::preview_tap::{PreviewSource, PreviewSwitch};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

fn config(host: &str, port: u16) -> CameraConfig {
    CameraConfig {
        version: 1,
        jxs: JxsTarget {
            host: host.into(),
            port,
            name: "strih-snv".into(),
            resend_hold_ms: 27,
            bpp_max: 8,
        },
        ndi: NdiSettings::default(),
        monitor: MonitorSettings::default(),
    }
}

fn meta() -> NodeMeta {
    NodeMeta {
        node: "cam3".into(),
        ndi_name: "CAM3 (usb)".into(),
        jxs_target: None,
        jxs_target_name: None,
        run_start_unix_ms: 1_795_142_950_000,
        run_id: None,
        version: "1.9.25".into(),
    }
}

#[test]
fn a_config_is_taken_whole_and_a_wrong_one_names_its_field() {
    let c = config("strih.lan", 7003);
    assert_eq!(CameraConfig::from_json(&c.to_json()), Ok(c.clone()));
    let with = |key: &str, value: Value| {
        let mut v: Value = serde_json::from_str(&c.to_json()).unwrap();
        v["jxs"][key] = value;
        CameraConfig::from_json(&v.to_string())
    };
    for (key, good) in [
        ("host", json!("")),
        ("host", json!("10.77.9.22")),
        ("host", json!("a".repeat(253))),
        ("port", json!(1)),
        ("port", json!(65535)),
        ("name", json!("")),
        ("name", json!("a".repeat(63))),
        ("resend_hold_ms", json!(0)),
        ("resend_hold_ms", json!(1000)),
        ("bpp_max", json!(1)),
        ("bpp_max", json!(12)),
    ] {
        assert!(with(key, good.clone()).is_ok(), "{key} {good}");
    }
    for (key, bad) in [
        ("host", json!("strih.lan:7003")),
        ("host", json!("strih lan")),
        ("host", json!("a".repeat(254))),
        ("port", json!(0)),
        ("name", json!("strih snv")),
        ("name", json!("a".repeat(64))),
        ("resend_hold_ms", json!(1001)),
        ("bpp_max", json!(0)),
        ("bpp_max", json!(13)),
    ] {
        let e = with(key, bad.clone()).unwrap_err();
        assert!(e.starts_with(&format!("jxs.{key} ")), "{bad}: {e}");
    }
    assert!(with("bpp", json!(4)).unwrap_err().contains("`bpp`"));
    let mut v: Value = serde_json::from_str(&c.to_json()).unwrap();
    v["version"] = json!(2);
    let e = CameraConfig::from_json(&v.to_string()).unwrap_err();
    assert!(e.starts_with("version 2"), "{e}");
    // the whole object: a missing key is no default
    v["version"] = json!(1);
    v["jxs"].as_object_mut().unwrap().remove("resend_hold_ms");
    let e = CameraConfig::from_json(&v.to_string()).unwrap_err();
    assert!(e.contains("resend_hold_ms"), "{e}");
}

#[test]
fn the_schema_lists_every_key_with_the_bounds_the_config_takes() {
    let s = schema();
    let c: Value = serde_json::from_str(&config("x", 1).to_json()).unwrap();
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&s["properties"]), keys(&c));
    let jxs = &s["properties"]["jxs"];
    assert_eq!(keys(&jxs["properties"]), keys(&c["jxs"]));
    assert_eq!(jxs["required"].as_array().unwrap().len(), 5);
    let bounds = |key: &str| {
        let p = &jxs["properties"][key];
        (p["minimum"].as_u64(), p["maximum"].as_u64())
    };
    assert_eq!(bounds("port"), (Some(1), Some(65535)));
    assert_eq!(bounds("resend_hold_ms"), (Some(0), Some(1000)));
    assert_eq!(bounds("bpp_max"), (Some(1), Some(12)));
}

#[test]
fn a_box_starts_with_its_drop_in() {
    let from = |target| CameraConfig::from_box(target, Some(" strih-snv "), 27, 8, 3);
    assert_eq!(
        from(Ok(Some("strih.lan:7003".into()))),
        (config("strih.lan", 7003), None)
    );
    // no target: the link is off, the port the one this camera's receiver would listen on
    let (off, error) = from(Ok(None));
    assert_eq!((off.jxs.target(), off.jxs.port, error), (None, 7003, None));
    assert_eq!(off.validate(), Ok(()));
    let (off, error) = from(Err("no port".into()));
    assert_eq!((off.jxs.target(), error), (None, Some("no port".into())));
    let (off, error) = from(Ok(Some("[::1]:7003".into())));
    assert_eq!(off.jxs.target(), None);
    assert!(error.unwrap().starts_with("jxs.host"));
    // a name it cannot take is only left out: the picture goes on
    let target = Ok(Some("strih.lan:7003".into()));
    let (on, error) = CameraConfig::from_box(target, Some("strih snv"), 27, 8, 3);
    assert_eq!(on.jxs.target(), Some("strih.lan:7003".into()));
    assert_eq!(on.jxs.machine(), None);
    assert!(error.unwrap().starts_with("jxs.name"));
}

#[test]
fn a_saved_config_wins_over_the_drop_in_and_a_broken_one_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("vcapture/config.json");
    let own = || (config("strih.lan", 7003), Some("why".to_string()));
    let r = Running::load(&file, own());
    assert_eq!((r.config, r.saved), (own().0, false));
    assert_eq!(r.error, own().1, "the drop-in's own refusal");
    save(&file, &config("10.77.8.22", 7003).to_json()).unwrap();
    let r = Running::load(&file, own());
    assert_eq!(r.config.jxs.host, "10.77.8.22");
    assert_eq!((r.source(), r.error), ("saved", None));
    std::fs::write(&file, "{").unwrap();
    let r = Running::load(&file, own());
    assert_eq!((r.source(), &r.config), ("drop-in", &own().0));
    let e = r.error.unwrap();
    assert!(
        e.starts_with(&file.display().to_string()) && e.ends_with("; why"),
        "{e}"
    );
    // a directory: it cannot be read
    let r = Running::load(dir.path(), own());
    assert!(
        !r.saved
            && r.error
                .unwrap()
                .starts_with(&dir.path().display().to_string())
    );
}

/// vstack#154: which library a camera takes was a setting from v1.9.43 to v2.2.0. It has one now, and
/// the files and clients that still name one are read, whatever they say.
#[test]
fn the_retired_ndi_libraries_are_read_and_never_written() {
    let c = config("strih.lan", 7003);
    let named = |ndi: Value| {
        let mut v: Value = serde_json::from_str(&c.to_json()).unwrap();
        v["ndi"] = ndi;
        v.to_string()
    };
    for ndi in [
        json!({"library": "sdk"}),
        json!({"library": "nstack", "monitor_library": "sdk"}),
        json!({"output": true, "monitor_library": "quic"}),
        json!({"library": null}),
    ] {
        let text = named(ndi);
        assert_eq!(CameraConfig::from_json(&text), Ok(c.clone()), "{text}");
        let file = CameraConfig::from_file(&text);
        assert_eq!(file, Ok((c.clone(), Vec::new())), "no warning: {text}");
    }
    let v: Value = serde_json::from_str(&c.to_json()).unwrap();
    assert_eq!(v["ndi"], json!({"output": true}));
    let mut off = c.clone();
    off.ndi.output = false;
    let file: Value = serde_json::from_str(&off.to_file()).unwrap();
    assert_eq!(file["ndi"], json!({"output": false}));
    assert_eq!(
        CameraConfig::from_file(&off.to_file()),
        Ok((off, Vec::new()))
    );
    // a version before 1.9.43 refuses the key: the file has it only when it says something
    let file: Value = serde_json::from_str(&c.to_file()).unwrap();
    assert_eq!(
        file.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["jxs", "version"]
    );
    let ndi = &schema()["properties"]["ndi"]["properties"];
    for library in ["library", "monitor_library"] {
        let entry = &ndi[library];
        assert_eq!(
            (&entry["deprecated"], &entry["readOnly"]),
            (&json!(true), &json!(true))
        );
    }
}

/// vstack#159: without this a camera that goes back to an older version loses its JPEG XS target.
#[test]
fn a_file_from_a_newer_version_keeps_what_is_known() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    let mut newer = serde_json::to_value(config("10.77.8.22", 7003)).unwrap();
    newer["jxs"]["fec"] = json!(true);
    newer["ndi"]["clock"] = json!("ptp");
    save(&file, &newer.to_string()).unwrap();
    let r = Running::load(&file, (config("strih.lan", 7003), None));
    assert_eq!(r.config, config("10.77.8.22", 7003));
    assert_eq!(r.source(), "saved");
    let version = env!("CARGO_PKG_VERSION");
    let left_out = "jxs.fec, ndi.clock";
    let said = format!("used without what vcapture {version} does not know: {left_out}");
    assert_eq!(r.error, Some(format!("{}: {said}", file.display())));
    // a PUT is refused as before
    let e = CameraConfig::from_json(&newer.to_string()).unwrap_err();
    assert!(e.contains("fec"), "{e}");
    let text = config("a", 1).to_json();
    let twice = text.replacen('{', r#"{"version": 1,"#, 1);
    let e = CameraConfig::from_json(&twice).unwrap_err();
    assert!(e.contains("duplicate field `version`"), "{e}");
}

/// vstack#173 (owner, 25.12.2026): where nobody takes the camera's NDI it can be switched off, and the
/// same setting brings it back.
#[test]
fn a_put_switches_the_ndi_output_off_and_on() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    let r = rig(file.clone());
    r.started(1);
    assert!(r.api.ndi_output(), "on where nobody has set it");
    let p = &schema()["properties"]["ndi"]["properties"]["output"];
    assert_eq!(
        (&p["type"], &p["default"]),
        (&json!("boolean"), &json!(true))
    );
    let mut c = r.api.running().config;
    c.ndi.output = false;
    let (status, v) = r.ask("PUT", "/api/config", None, &c.to_json());
    assert_eq!((status, &v["ndi"]["output"]), (200, &json!(false)));
    assert!(!r.api.ndi_output());
    assert_eq!(r.starts.lock().unwrap().len(), 1, "JPEG XS runs on");
    // the file says only that, and a start reads it
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["ndi"], json!({"output": false}));
    let again = rig(file.clone());
    assert!(!again.api.ndi_output());
    // a PUT that does not name it asks for the default
    let before = config("strih.lan", 7003).to_file();
    assert_eq!(r.ask("PUT", "/api/config", None, &before).0, 200);
    assert!(r.api.ndi_output());
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(!saved.contains("ndi"), "{saved}");
}

/// vstack#179 (owner 26.12.2026): cam5's monitor shows layout 3 after a start, and what a double press
/// chose stays when another setting is written.
#[test]
fn a_put_sets_the_picture_after_a_start() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    let start = || {
        let preview = PreviewSwitch::new();
        let mut r = rig(file.clone());
        r.api = r.api.with_preview(Arc::clone(&preview));
        (r, preview)
    };
    let put = |r: &Rig, c: &CameraConfig| r.ask("PUT", "/api/config", None, &c.to_json()).0;
    let p = &schema()["properties"]["monitor"]["properties"]["start"];
    let words = [
        PreviewSource::Strih,
        PreviewSource::Local,
        PreviewSource::CameraAndInfo,
    ]
    .map(|s| {
        let word = serde_json::to_value(s).unwrap();
        assert_eq!(word, s.mode(), "the word of video.json's display.mode");
        word
    });
    assert_eq!(
        (&p["enum"], &p["default"]),
        (&json!(words), &json!("interkom"))
    );

    let (r, preview) = start();
    assert_eq!(preview.source(), PreviewSource::Strih, "nobody has set it");
    let mut c = r.api.running().config;
    c.monitor.start = PreviewSource::CameraAndInfo;
    assert_eq!(put(&r, &c), 200);
    assert_eq!(preview.source(), PreviewSource::CameraAndInfo, "at once");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved["monitor"], json!({"start": "camera_info"}));
    // another setting leaves what the button chose
    preview.toggle();
    c.jxs.bpp_max = 6;
    assert_eq!(put(&r, &c), 200);
    assert_eq!(preview.source(), PreviewSource::Strih);
    // the next start reads the file
    let (r, preview) = start();
    assert_eq!(preview.source(), PreviewSource::CameraAndInfo);
    // a config without it asks for the default, and an unknown picture is refused
    let mut v = serde_json::to_value(&c).unwrap();
    v["monitor"]["start"] = json!("layout 3");
    let e = CameraConfig::from_json(&v.to_string()).unwrap_err();
    assert!(e.contains("layout 3") && e.contains("camera_info"), "{e}");
    c.monitor = MonitorSettings::default();
    assert!(
        !c.to_file().contains("monitor"),
        "an older version reads it"
    );
    assert_eq!(put(&r, &c), 200);
    assert_eq!(preview.source(), PreviewSource::Strih);
}

/// vstack#173: the thread that sends follows it, and nothing is said to send while it is off.
#[test]
fn the_sender_follows_the_ndi_output() {
    let dir = tempfile::tempdir().unwrap();
    let r = rig(dir.path().join("config.json"));
    let mut c = r.api.running().config;
    let mut put = |on: bool| {
        c.ndi.output = on;
        assert_eq!(r.ask("PUT", "/api/config", None, &c.to_json()).0, 200);
    };
    let library = r.api.ndi_library();
    let open = || library.open(Ok::<_, String>);
    let fails = || library.open(|_| Err::<Library, _>("no file"));
    let mut output = NdiOutput::new(open().ok());
    let sent = || r.api.ndi_sent_uncounted();
    assert_eq!(
        r.api.follow_ndi_output(&mut output, fails),
        Some(&mut Library::Nstack)
    );
    assert_eq!(sent(), None, "what was emitted");
    put(false);
    assert_eq!(r.api.follow_ndi_output(&mut output, fails), None);
    assert_eq!(library.now(), (None, None), "nothing sends");
    put(true);
    // vstack#154: nothing takes the place of a library that is missing. The camera goes on without its
    // NDI, the status says why, and it is tried again
    assert_eq!(r.api.follow_ndi_output(&mut output, fails), None);
    assert_eq!(sent(), Some(0), "on, but it could not be opened");
    let why = Some("nstack cannot be used: no file".to_string());
    assert_eq!(library.now(), (None, why));
    let mut output = NdiOutput::new(None);
    assert_eq!(
        r.api.follow_ndi_output(&mut output, open),
        Some(&mut Library::Nstack)
    );
    assert_eq!(library.now(), (Some(Library::Nstack), None));
    assert_eq!(sent(), None);
}

/// Review of v2.3.0: switched off while a sender that fails was being opened, the camera went on saying
/// that its library cannot be used.
#[test]
fn an_output_that_is_off_has_nothing_wrong_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let r = rig(dir.path().join("config.json"));
    let library = r.api.ndi_library();
    let mut output = NdiOutput::<Library>::new(None);
    let switched_off_meanwhile = || {
        library.open(|_| {
            let mut c = r.api.running().config;
            c.ndi.output = false;
            assert_eq!(r.ask("PUT", "/api/config", None, &c.to_json()).0, 200);
            Err::<Library, _>("no file")
        })
    };
    let sender = r.api.follow_ndi_output(&mut output, switched_off_meanwhile);
    assert_eq!(sender, None);
    let never = || -> Result<Library, String> { panic!("it is off") };
    assert_eq!(r.api.follow_ndi_output(&mut output, never), None);
    assert_eq!(library.now(), (None, None));
}

const TRIAL: &str = "NDI_TRIAL";
const TRIAL_FILE: &str = "NDI_TRIAL_FILE";

/// The camera's process of a test that started itself ([`camera`]): its nstack hangs while it is
/// loaded (with the loader's lock, as a real one would), ends the process, or takes 5 s.
fn camera_that_starts_nstack() {
    let Some(trial) = std::env::var_os(TRIAL) else {
        return;
    };
    tracing_subscriber::fmt().init();
    let file = std::path::PathBuf::from(std::env::var_os(TRIAL_FILE).unwrap());
    let library = file.with_file_name("hangs.so");
    let r = rig(file);
    let opened = r.api.ndi_library().open(|wanted| {
        match trial.to_str() {
            Some("hangs") => {
                use std::os::unix::ffi::OsStrExt;
                let path = std::ffi::CString::new(library.as_os_str().as_bytes()).unwrap();
                // SAFETY: loads the library this test built; it never returns
                assert!(!unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW) }.is_null());
            }
            Some("crashes") => std::process::abort(),
            _ => std::thread::sleep(std::time::Duration::from_secs(5)),
        }
        Ok::<_, String>(wanted)
    });
    panic!("it went on with {opened:?}");
}

/// Starts the test `name` as the camera's process, with a saved config.
fn camera(name: &str, trial: &str, dir: &std::path::Path) -> std::process::Child {
    let file = dir.join("config.json");
    save(&file, &config("strih.lan", 7003).to_file()).unwrap();
    std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("camera_config_126::{name}"),
            "--nocapture",
        ])
        .envs([(TRIAL, trial.as_ref()), (TRIAL_FILE, file.as_os_str())])
        .spawn()
        .unwrap()
}

/// How `camera` ended, `None` = not within 20 s.
fn ended(mut camera: std::process::Child) -> Option<std::process::ExitStatus> {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < end {
        if let Some(status) = camera.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    camera.kill().unwrap();
    None
}

/// Reviews of v1.9.43: a library that hangs or ends the process at its start cost the camera every
/// start after it, and with it the capture and JPEG XS. It may cost one.
#[test]
fn a_library_that_ended_the_camera_is_not_started_again() {
    camera_that_starts_nstack();
    let starts = |library: Library| Ok::<_, String>(library);
    for (trial, code) in [("hangs", Some(82)), ("crashes", None)] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("hangs.c");
        let hangs = "#include <unistd.h>\n\
            __attribute__((constructor)) static void hang(void) { for (;;) pause(); }\n";
        std::fs::write(&source, hangs).unwrap();
        let built = std::process::Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .args([&dir.path().join("hangs.so"), &source])
            .status();
        assert!(built.unwrap().success());
        let name = "a_library_that_ended_the_camera_is_not_started_again";
        let status = ended(camera(name, trial, dir.path())).map(|s| s.code());
        assert_eq!(status, Some(code), "{trial}");

        let file = dir.path().join("config.json");
        let r = rig(file.clone());
        let why = "nstack cannot be used: its last start ended the program or did not come back; \
                   to try it again, switch the NDI output off and on";
        let refused = (None, Some(why.to_string()));
        let not = |library: Library| -> Result<Library, String> { panic!("{library:?}") };
        let open = || r.api.ndi_library().open(starts);
        assert_eq!(r.api.ndi_library().open(not), Err(why.to_string()));
        assert_eq!(r.api.ndi_library().now(), refused);
        // not when the capture side ends and comes again, nor for a change of the link
        r.api.detach();
        assert_eq!(r.api.ndi_library().open(not), Err(why.to_string()));
        let mut c = r.api.running().config;
        c.jxs.bpp_max = 6;
        let mut put = |output| {
            c.ndi.output = output;
            assert_eq!(r.ask("PUT", "/api/config", None, &c.to_json()).0, 200);
        };
        put(true);
        assert_eq!(r.api.ndi_library().open(not), Err(why.to_string()));
        assert_eq!(r.api.ndi_library().now(), refused);
        let next = rig(file.clone());
        assert_eq!(next.api.ndi_library().open(not), Err(why.to_string()));
        // the output off and on: it is tried again, and once it started, so it does at the next start
        put(false);
        put(true);
        assert_eq!(open(), Ok(Library::Nstack));
        assert_eq!(r.api.ndi_library().now(), (Some(Library::Nstack), None));
        let next = rig(file);
        assert_eq!(next.api.ndi_library().open(starts), Ok(Library::Nstack));
        assert_eq!(next.api.ndi_library().now(), (Some(Library::Nstack), None));
    }
}

/// vstack#154: the camera off and on by hand tries both ends again; the monitor has no switch of its own.
#[test]
fn a_camera_switched_off_and_on_tries_its_libraries_again() {
    let dir = tempfile::tempdir().unwrap();
    for mark in ["ndi-library-starts", "ndi-monitor-library-starts"] {
        std::fs::write(dir.path().join(mark), "nstack").unwrap();
    }
    let r = rig(dir.path().join("config.json"));
    let (sender, monitor) = (r.api.ndi_library(), r.api.monitor_library());
    let there = |_: Library| Ok::<_, String>(());
    let not = |_: Library| -> Result<(), String> { panic!("it ended the camera") };
    let tries = || {
        let sent = sender.open(not).is_err();
        monitor.for_search(not);
        (sent, monitor.problem())
    };
    let (refused, why) = tries();
    assert!(refused);
    let again = "to try it again, switch the camera off and on";
    assert!(why.as_ref().is_some_and(|w| w.ends_with(again)), "{why:?}");
    // the capture side that ends by itself is no switch
    r.api.detach();
    assert_eq!(tries(), (true, why));
    r.api.switched_off();
    assert_eq!(sender.open(there), Ok(()));
    assert_eq!(monitor.for_search(there), Library::Nstack);
    assert_eq!(sender.now(), (Some(Library::Nstack), None));
    assert_eq!(monitor.now(), (Some(Library::Nstack), None));
}

/// systemd stops vcapture with SIGTERM, also in the second in which the library starts: that says
/// nothing about the library.
#[test]
fn a_camera_stopped_while_a_library_starts_tries_it_again() {
    use std::os::unix::process::ExitStatusExt;
    camera_that_starts_nstack();
    let dir = tempfile::tempdir().unwrap();
    let name = "a_camera_stopped_while_a_library_starts_tries_it_again";
    let camera = camera(name, "takes its time", dir.path());
    let mark = dir.path().join("ndi-library-starts");
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !mark.exists() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(mark.exists());
    // SAFETY: a signal to the child of this test
    assert_eq!(unsafe { libc::kill(camera.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(ended(camera).map(|s| s.signal()), Some(Some(libc::SIGTERM)));
    let r = rig(dir.path().join("config.json"));
    let opened = r.api.ndi_library().open(Ok::<_, String>);
    assert_eq!(opened, Ok(Library::Nstack));
}

#[test]
fn a_config_kept_in_memory_only_says_so() {
    let ram = tempfile::tempdir_in("/dev/shm").unwrap();
    let file = ram.path().join("config.json");
    let r = rig(file.clone());
    assert_eq!(r.api.running().error, None, "nothing saved yet");
    let body = config("y", 2).to_json();
    assert_eq!(r.ask("PUT", "/api/config", None, &body).0, 200);
    let e = r.api.running().error.unwrap();
    assert!(e.contains("next reboot forgets"), "{e}");
    let again = Running::load(&file, (config("x", 1), None));
    assert_eq!((again.source(), again.error), ("saved", Some(e)));
    // no half-written file stays when the rename fails (the target is a directory)
    let dir = ram.path().join("dir.json");
    std::fs::create_dir(&dir).unwrap();
    assert!(save(&dir, "{}").is_err());
    assert!(!ram.path().join("dir.tmp").exists());
}

/// The API over a link that never starts: each start asked for is noted.
struct Rig {
    api: ConfigApi,
    counters: Arc<CamboxVideoCounters>,
    starts: Arc<Mutex<Vec<JxsTarget>>>,
    _feed: JxsFeed,
}

fn rig(file: std::path::PathBuf) -> Rig {
    let starts: Arc<Mutex<Vec<JxsTarget>>> = Arc::default();
    let noted = starts.clone();
    let running = Running::load(&file, (config("strih.lan", 7003), None));
    let (switch, feed) = jxs_switch::start(
        &running.config.jxs,
        Box::new(move |to| {
            noted.lock().unwrap().push(to.clone());
            None
        }),
    )
    .unwrap();
    let counters = Arc::new(CamboxVideoCounters::default());
    Rig {
        api: ConfigApi::new(running, file, Some(switch), counters.clone()),
        counters,
        starts,
        _feed: feed,
    }
}

impl Rig {
    fn ask(&self, method: &str, path: &str, if_match: Option<&str>, body: &str) -> (u16, Value) {
        let r = self
            .api
            .answer(&Request {
                method: method.into(),
                path: path.into(),
                if_match: if_match.map(str::to_string),
                body: body.into(),
                who: "test".into(),
            })
            .expect("the API's own path");
        let v = serde_json::from_str(&r.body).expect("json");
        if r.status == 200 && path == "/api/config" {
            assert_eq!(r.etag, Some(self.api.running().config.etag()));
        }
        (r.status, v)
    }

    fn started(&self, count: usize) -> Vec<JxsTarget> {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while self.starts.lock().unwrap().len() < count && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        self.starts.lock().unwrap().clone()
    }
}

#[test]
fn a_put_is_saved_applied_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("new/config.json");
    let r = rig(file.clone());
    let read = r.api.running().config.etag();
    r.counters.note_jxs_connected(1);
    let to = config("10.77.8.22", 7003);
    let (code, v) = r.ask("PUT", "/api/config", Some(&read), &to.to_json());
    assert_eq!((code, v["jxs"]["host"].as_str()), (200, Some("10.77.8.22")));
    assert_eq!(r.started(2)[1], to.jxs);
    assert_eq!(r.counters.snapshot().jxs_connected_at_ms, None);
    assert_eq!(r.ask("GET", "/api/config", None, "").1, v);
    assert_eq!(r.api.running().source(), "saved");
    // the next start of the program runs on it
    assert_eq!(Running::load(&file, (config("x", 1), None)).config, to);

    // the revision it was read at is gone: refused, nothing changes
    let (code, v) = r.ask("PUT", "/api/config", Some(&read), &config("y", 2).to_json());
    assert_eq!(code, 412);
    assert!(v["error"].as_str().unwrap().contains("changed"), "{v}");
    let (code, v) = r.ask("PUT", "/api/config", None, "{}");
    assert_eq!(code, 400);
    assert!(v["error"].as_str().unwrap().contains("version"), "{v}");
    assert_eq!(r.api.running().config, to);
    assert_eq!(r.ask("GET", "/api/schema", None, ""), (200, schema()));
}

#[test]
fn a_put_that_keeps_the_link_does_not_restart_it() {
    let dir = tempfile::tempdir().unwrap();
    let r = rig(dir.path().join("config.json"));
    r.counters.note_jxs_connected(1);
    let mut to = config("strih.lan", 7003);
    to.jxs.name = "strih-pp".into();
    assert_eq!(r.ask("PUT", "/api/config", None, &to.to_json()).0, 200);
    assert!(r.counters.snapshot().jxs_connected_at_ms.is_some());
    // each part of the link restarts it
    for (n, change) in [
        |j: &mut JxsTarget| j.port = 7004,
        |j: &mut JxsTarget| j.resend_hold_ms = 0,
        |j: &mut JxsTarget| j.bpp_max = 4,
        |j: &mut JxsTarget| j.host = String::new(),
    ]
    .iter()
    .enumerate()
    {
        change(&mut to.jxs);
        assert_eq!(r.ask("PUT", "/api/config", None, &to.to_json()).0, 200);
        assert_eq!(r.started(n + 2).len(), n + 2);
    }
    assert_eq!(r.started(5)[1].name, "strih-pp");
}

#[test]
fn a_config_that_cannot_be_saved_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), "").unwrap();
    // its directory is a file, as unwritable as a camera's read-only root
    let r = rig(dir.path().join("file/config.json"));
    let before = r.api.running();
    let (code, v) = r.ask("PUT", "/api/config", None, &config("y", 2).to_json());
    assert_eq!(code, 500);
    assert!(v["error"].as_str().unwrap().contains("not saved"), "{v}");
    assert_eq!(r.api.running(), before);
    assert_eq!(r.started(1).len(), 1);
}

#[test]
fn a_new_link_starts_its_counters_anew_and_the_nodes_total_goes_on() {
    let c = CamboxVideoCounters::default();
    let window = JxsWindow {
        frames: 150,
        slices: 2400,
        dropped_busy: 2,
        bpp: 8,
        ..Default::default()
    };
    c.note_jxs_connected(1_795_142_951_000);
    c.note_jxs_window(7, &window);
    std::thread::sleep(std::time::Duration::from_millis(5));
    c.note_jxs_link_changed();
    let s = c.snapshot();
    assert!(s.jxs_since_mono_ms >= 5);
    let zero = CounterSnapshot {
        now_mono_ms: s.now_mono_ms,
        jxs_since_mono_ms: s.jxs_since_mono_ms,
        jxs_dropped_before: 2,
        ..CamboxVideoCounters::default().snapshot()
    };
    assert_eq!(s, zero, "nothing of the old link is left");
    // the new link's first window is no gap in the old one's numbers
    c.note_jxs_window(1, &window);
    let s = c.snapshot();
    assert_eq!((s.jxs_windows_unread, s.jxs_frames), (0, 150));
    let doc = render_json(&meta(), &s, 1);
    assert_eq!(doc["send_dropped_busy"], 4);
}

#[test]
fn the_status_gives_a_new_link_its_grace_and_names_a_refused_config() {
    use camera_box::cambox_status::{judge, render_route, Health, STATUS_GRACE_MS};
    let mut m = meta();
    m.jxs_target = Some("strih.lan:7003".into());
    let mut s = CounterSnapshot {
        now_mono_ms: 1_000_000,
        window_mono_ms: Some(999_000),
        window_fps_milli: Some(50_000),
        capture_fps_milli: Some(50_000),
        ..Default::default()
    };
    assert_eq!(judge(&m, &s).0, Health::Warn, "up since the start");
    s.jxs_since_mono_ms = s.now_mono_ms - STATUS_GRACE_MS;
    assert_eq!(judge(&m, &s).0, Health::Ok);
    s.jxs_since_mono_ms -= 1;
    assert_eq!(judge(&m, &s).0, Health::Warn);
    // connected, no window yet: the same grace
    s.jxs_connected_at_ms = Some(1);
    assert_eq!(judge(&m, &s).0, Health::Warn);
    s.jxs_since_mono_ms += 1;
    assert_eq!(judge(&m, &s).0, Health::Ok);

    let none = std::path::Path::new("/nonexistent/machine.json");
    let on = (rig_service::PowerState::On, None);
    let status = |config| -> Value {
        serde_json::from_str(&render_route("/api/status", &m, &s, 0, none, config, on).unwrap())
            .unwrap()
    };
    let v = status(Some(("saved", None)));
    assert_eq!(
        (&v["config_source"], &v["config_error"], &v["health"]),
        (&json!("saved"), &Value::Null, &json!("ok"))
    );
    let v = status(Some(("drop-in", Some("bad file"))));
    assert_eq!(
        (&v["config_error"], &v["health"]),
        (&json!("bad file"), &json!("warn"))
    );
    assert_eq!(v["problems"], json!(["the camera's settings: bad file"]));
    // NDI without its library (vstack#154)
    let mut ndi = s.clone();
    ndi.ndi_library = (Some(Library::Nstack), None);
    let status = |s: &CounterSnapshot, on| -> Value {
        let config = Some(("saved", None));
        serde_json::from_str(&render_route("/api/status", &m, s, 0, none, config, on).unwrap())
            .unwrap()
    };
    let v = status(&ndi, on);
    assert_eq!(
        (&v["ndi_library"], &v["health"]),
        (&json!("nstack"), &json!("ok"))
    );
    ndi.ndi_library = (None, Some("nstack cannot be used: x".into()));
    let v = status(&ndi, on);
    assert_eq!(
        (&v["ndi_library"], &v["health"]),
        (&Value::Null, &json!("warn"))
    );
    let why = "NDI library: nstack cannot be used: x";
    assert_eq!(v["problems"], json!([why]));
    let off = status(&ndi, (rig_service::PowerState::Off, None));
    assert_eq!(
        (&off["ndi_library"], &off["health"]),
        (&Value::Null, &json!("ok"))
    );
    // and the monitor's
    let mut ndi = s.clone();
    assert_eq!(status(&ndi, on)["ndi_monitor_library"], Value::Null);
    ndi.monitor_library = (Some(Library::Nstack), None);
    let v = status(&ndi, on);
    assert_eq!(
        (&v["ndi_monitor_library"], &v["health"]),
        (&json!("nstack"), &json!("ok"))
    );
    ndi.monitor_library = (None, Some("nstack cannot be used: x".into()));
    let v = status(&ndi, on);
    assert_eq!(v["health"], "warn");
    let why = "NDI library of the monitor: nstack cannot be used: x";
    assert_eq!(v["problems"], json!([why]));
    let off = status(&ndi, (rig_service::PowerState::Off, None));
    assert_eq!(
        (&off["ndi_monitor_library"], &off["health"]),
        (&Value::Null, &json!("ok"))
    );
    // a warning never hides a bad node
    s.window_mono_ms = Some(0);
    let v: Value = serde_json::from_str(
        &render_route(
            "/api/status",
            &m,
            &s,
            0,
            none,
            Some(("drop-in", Some("x"))),
            on,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(v["health"], "bad");
}

/// One raw exchange with the server.
fn talk(port: u16, request: &str) -> String {
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    // a server that refuses early may stop reading
    let _ = c.write_all(request.as_bytes());
    let _ = c.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    c.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn the_server_reads_a_puts_headers_and_body_and_refuses_a_bad_length() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        serve_api(
            listener,
            |_| None,
            |r: &Request| {
                (r.path == "/echo").then(|| camera_box::cambox_video_http::Response {
                    etag: Some("\"t\"".into()),
                    ..camera_box::cambox_video_http::Response::json(200, "OK", format!("{r:?}"))
                })
            },
        )
    });
    let body = "x".repeat(16 * 1024);
    let put = |length: &str, body: &str| {
        talk(
            port,
            &format!(
                "PUT /echo?q HTTP/1.1\r\nIF-match: \"a\"\r\nIf-Match: \"b\"\r\nUser-Agent: d\"c\r\n{length}\r\n{body}"
            ),
        )
    };
    let ok = put(&format!("Content-Length: {}\r\n", body.len()), &body);
    assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
    assert!(ok.contains("\r\nETag: \"t\"\r\n"), "{ok}");
    for part in [
        r#"if_match: Some("\"a\", \"b\"")"#,
        r#"path: "/echo""#,
        &format!("body: \"{body}\""),
        "who: \"127.0.0.1:",
        r#" \"d\\\"c\"""#,
    ] {
        assert!(ok.contains(part), "{part}: {ok}");
    }
    // only its Content-Length is the body
    assert!(put("Content-Length: 2\r\n", "abcd").contains("body: \"ab\""));
    for (length, body, code) in [
        ("", "x", "411"),
        ("Content-Length: x\r\n", "x", "400"),
        ("Content-Length: 16385\r\n", "x", "413"),
        ("Content-Length: 5\r\n", "x", "400"),
    ] {
        let r = put(length, body);
        assert!(r.starts_with(&format!("HTTP/1.1 {code} ")), "{length}: {r}");
        assert!(r.contains("{\"error\":"), "{r}");
    }
    let head = talk(port, "HEAD /echo HTTP/1.1\r\n\r\n");
    assert!(
        head.ends_with("\r\n\r\n") && head.contains("200 OK"),
        "{head}"
    );
    assert!(talk(port, "PUT /nope HTTP/1.1\r\nContent-Length: 0\r\n\r\n").contains(" 405 "));
}

/// The whole way with the real sender: the frames go to one receiver, a PUT moves them to another,
/// and the first one gets nothing more.
#[cfg(feature = "jxs")]
#[test]
fn a_put_moves_the_running_picture_to_the_new_receiver() {
    use camera_box::jxs_send::{JxsFrame, JxsSender};
    use std::time::{Duration, Instant};
    let rx = || {
        let s = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        s.set_nonblocking(true).unwrap();
        let port = s.local_addr().unwrap().port();
        (s, port)
    };
    let ((a, port_a), (b, port_b)) = (rx(), rx());
    let got = |s: &std::net::UdpSocket| {
        let mut buf = [0u8; 9000];
        let mut n = 0;
        while s.recv(&mut buf).is_ok() {
            n += 1;
        }
        n
    };
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.json");
    let running = Running::load(&file, (config("127.0.0.1", port_a), None));
    let env = JxsSender::env_settings();
    let (switch, feed) = jxs_switch::start(
        &running.config.jxs,
        Box::new(move |to| {
            JxsSender::start_camera_link(
                to.target().as_deref(),
                "CAM3",
                &env,
                to.bpp_max,
                to.resend_hold_ms,
                (1920, 1080),
                || true,
            )
        }),
    )
    .unwrap();
    let counters = Arc::new(CamboxVideoCounters::default());
    let api = ConfigApi::new(running, file, Some(switch), counters.clone());
    let (w, h) = (1920u32, 1080u32);
    let picture = vec![0x80u8; (w * h * 2) as usize];
    let mut k = 0i64;
    // offer the picture at 30 fps until `done`; false = not within 20 s
    let mut run = |feed: &JxsFeed, done: &mut dyn FnMut() -> bool| {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            feed.offer(&JxsFrame {
                data: &picture,
                width: w,
                height: h,
                stride: w * 2,
                yuyv: true,
                timecode_100ns: 17_618_456_000_000_000 + k * 10_000_000 / 30,
                capture_realtime_100ns: 0,
                emit_fps: 30,
                signal: None,
            });
            feed.poll(|window| counters.note_jxs_poll(window));
            k += 1;
            std::thread::sleep(Duration::from_millis(33));
            if done() {
                return true;
            }
        }
        false
    };
    assert!(
        run(&feed, &mut || got(&a) > 0),
        "the first receiver's picture"
    );
    let put = Request {
        method: "PUT".into(),
        path: "/api/config".into(),
        if_match: None,
        body: config("127.0.0.1", port_b).to_json(),
        who: "test".into(),
    };
    assert_eq!(api.answer(&put).unwrap().status, 200);
    assert!(
        run(&feed, &mut || got(&b) > 0),
        "the second receiver's picture"
    );
    // the old link closed before the new one started
    got(&a);
    let mut turns = 0;
    assert!(run(&feed, &mut || {
        turns += 1;
        turns == 10
    }));
    assert_eq!(got(&a), 0, "the first receiver gets nothing more");
    assert!(counters.snapshot().jxs_connected_at_ms.is_some());
    // off: nothing leaves
    let off = Request {
        body: config("", port_b).to_json(),
        ..put
    };
    assert_eq!(api.answer(&off).unwrap().status, 200);
    std::thread::sleep(Duration::from_millis(500));
    got(&b);
    turns = 0;
    assert!(run(&feed, &mut || {
        turns += 1;
        turns == 5
    }));
    assert_eq!(got(&b), 0);
}

/// The capture ended: the link it had is closed, and a late change starts none.
#[cfg(feature = "jxs")]
#[test]
fn one_link_runs_at_a_time_and_none_outlives_the_capture() {
    use camera_box::jxs_send::{BppMode, JxsSender, SenderOptions};
    // each running link holds one clone, in its connector that never connects
    let held = Arc::new(());
    let of_links = held.clone();
    // how many links ran when each start was asked for
    let asked: Arc<Mutex<Vec<usize>>> = Arc::default();
    let starts = asked.clone();
    // a start of "slow" waits here, as one with a slow name lookup does
    let (go, slow) = std::sync::mpsc::channel::<()>();
    let (switch, feed) = jxs_switch::start(
        &config("a", 1).jxs,
        Box::new(move |to| {
            // a closed link's connector goes at its next 5 ms try
            let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while Arc::strong_count(&of_links) > 2 && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            starts
                .lock()
                .unwrap()
                .push(Arc::strong_count(&of_links) - 2);
            let holds = of_links.clone();
            if to.host == "slow" {
                slow.recv().unwrap();
            }
            JxsSender::start_retrying(
                to.target().as_deref(),
                "CAM3",
                SenderOptions::new(BppMode::Fixed(4), None),
                || true,
                move |_: &str| {
                    let _ = &holds;
                    Err(std::io::Error::from_raw_os_error(libc::ENETUNREACH))
                },
                std::time::Duration::from_millis(5),
            )
        }),
    )
    .unwrap();
    let within = |what: &str, done: &dyn Fn() -> bool| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done() {
            assert!(std::time::Instant::now() < end, "{what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let links = || Arc::strong_count(&held) - 2;
    assert_eq!(links(), 1);
    // a change that comes while an earlier one still starts: the earlier link is never put in, so
    // each start finds none running
    switch.change(&config("slow", 1).jxs, || ());
    within("the slow start", &|| asked.lock().unwrap().len() == 2);
    switch.change(&config("c", 1).jxs, || ());
    go.send(()).unwrap();
    within("the newest start", &|| asked.lock().unwrap().len() == 3);
    within("one link runs", &|| links() == 1);
    assert_eq!(*asked.lock().unwrap(), [0, 0, 0]);
    drop(feed);
    within("the capture's link closes", &|| links() == 0);
    // vstack#134: nothing opens after the capture's end, not even for a moment
    switch.change(&config("b", 2).jxs, || ());
    let closed = switch.close();
    within("the link's thread ends", &|| closed.is_finished());
    closed.join().unwrap();
    assert_eq!(asked.lock().unwrap().len(), 3);
    assert_eq!(
        Arc::strong_count(&held),
        1,
        "no link, and no thread to start one"
    );
}
