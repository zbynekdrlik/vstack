use super::*;
use crate::config::Sources;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use tower::ServiceExt;

/// Screens without threads: the API reads what the tests set in their counters.
struct NoThreads;

impl crate::screens::Launch for NoThreads {
    fn screen(&self, _: &Arc<crate::screens::Screen>) {}
    fn feed(&self, _: &Arc<crate::screens::Feeder>) {}
}

/// A process on cores 0-3 whose kernel refuses a set naming core 9 (an offline core).
struct Cores(Mutex<Vec<u32>>);

impl crate::cpus::Tasks for Cores {
    fn tids(&self) -> std::io::Result<Vec<i32>> {
        Ok(vec![1])
    }
    fn set(&self, _: i32, cpus: &[u32]) -> std::io::Result<()> {
        if cpus.contains(&9) {
            return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
        }
        *self.0.lock().unwrap() = cpus.to_vec();
        Ok(())
    }
    fn get(&self) -> std::io::Result<Vec<u32>> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn state(dir: &tempfile::TempDir) -> (AppState, watch::Receiver<Config>) {
    let (tx, rx) = watch::channel(Config::default());
    let libraries = crate::libraries::Libraries::new(dir.path().join("ndi-library-starts"));
    let screens = crate::screens::Screens::new(Arc::new(NoThreads), libraries);
    screens.apply(&Config::default());
    let s = AppState {
        run_id: run_id(0x18f, 7),
        config: tx,
        config_path: dir.path().join("vdisplay.json"),
        screens,
        put_lock: Arc::default(),
        config_error: Arc::default(),
        running: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        listing: Arc::new(tokio::sync::Semaphore::new(1)),
        listing_wait: LISTING_WAIT,
        listing_since: Arc::default(),
        cpus: Arc::new(crate::cpus::Affinity::new(Arc::new(Cores(Mutex::new(
            vec![0, 1, 2, 3],
        ))))),
        sources: Arc::new(|library| Sources {
            ndi: vec![crate::config::NdiSource {
                name: match library {
                    VideoLibrary::Sdk => "STRIH-SNV (program)".into(),
                    VideoLibrary::Nstack => "STRIH-SNV (program, seen by nstack)".into(),
                },
                address: Some("10.77.9.20:5961".into()),
            }],
            pcms: vec!["hdmi:CARD=PCH,DEV=0".into()],
            cards: vec![],
            errors: vec![],
        }),
        connectors: Arc::new(|| vec!["HDMI-A-1".into(), "HDMI-A-2".into()]),
        usage: Arc::new(crate::usage::UsageStore::open(
            dir.path().join("ui-usage.json"),
        )),
        machine_path: dir.path().join("machine.json"),
        state_path: dir.path().join("state.json"),
        state_error: Arc::default(),
        on_power: Arc::new(|_| {}),
    };
    (s, rx)
}

/// The default config's one screen, running.
fn screen(s: &AppState) -> Arc<crate::screens::Screen> {
    s.screens.screen("auto").expect("the default screen runs")
}

fn counters(s: &AppState) -> Arc<Counters> {
    screen(s).sink.counters.clone()
}

/// The default config's one screen, to change.
fn auto(c: &mut Config) -> &mut crate::config::ScreenConfig {
    c.screens.get_mut("auto").expect("the default screen")
}

async fn call(
    s: &AppState,
    method: &str,
    uri: &str,
    body: &str,
) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = router(s.clone()).oneshot(req).await.unwrap();
    let code = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (code, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn the_status_carries_the_version_config_and_counters() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    Counters::add(&counters(&s).video_presented, 7);
    counters(&s).set_source(Some("STRIH-SNV (interkom)".into()));
    counters(&s).av_offset_us.store(-1500, Ordering::Relaxed);
    counters(&s)
        .limiter_reduction_mdb
        .store(-3250, Ordering::Relaxed);
    screen(&s).rates.lock().unwrap().video_presented_fps = 50.0;
    let (code, v) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(v["app"], "vdisplay");
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["config"]["screens"]["auto"]["output"]["mode"], "auto");
    assert_eq!(v["screens"]["auto"]["ndi_connected"], true);
    assert_eq!(
        v["screens"]["auto"]["ndi_source_name"],
        "STRIH-SNV (interkom)"
    );
    assert_eq!(v["screens"]["auto"]["totals"]["video_presented"], 7);
    assert_eq!(v["screens"]["auto"]["rates"]["video_presented_fps"], 50.0);
    assert_eq!(v["screens"]["auto"]["av_offset_ms"], -1.5);
    assert_eq!(v["screens"]["auto"]["limiter_reduction_db"], -3.25);
    // nothing measured yet: no sound or picture delay, no wait, no console problem
    assert_eq!(
        v["screens"]["auto"]["sound_delay_ms"],
        serde_json::Value::Null
    );
    assert_eq!(
        v["screens"]["auto"]["picture_delay_ms"],
        serde_json::Value::Null
    );
    assert_eq!(v["screens"]["auto"]["picture_hold_ms"], 0.0);
    assert_eq!(v["console_error"], serde_json::Value::Null);
    // vstack#51: no receiver, no output yet
    assert_eq!(v["screens"]["auto"]["ndi_color"], serde_json::Value::Null);
    assert_eq!(v["screens"]["auto"]["ndi_frame"], serde_json::Value::Null);
    assert_eq!(
        v["screens"]["auto"]["ndi_bandwidth"],
        serde_json::Value::Null
    );
    assert_eq!(
        v["screens"]["auto"]["output_format"],
        serde_json::Value::Null
    );
    assert!(v["screens"]["auto"]["totals"]["cpu_us"].as_u64().unwrap() > 0);
    counters(&s).set_receive(Some(("UYVY_BGRA", crate::config::VideoBandwidth::Preview)));
    counters(&s).set_output_format(Some("YUYV"));
    counters(&s).set_ndi_frame(Some((1280, 720)));
    counters(&s)
        .sound_delay_us
        .store(123_500, Ordering::Relaxed);
    counters(&s)
        .picture_delay_us
        .store(97_250, Ordering::Relaxed);
    counters(&s)
        .picture_hold_us
        .store(72_500, Ordering::Relaxed);
    *counters(&s).console_error.lock().unwrap() = Some("KDSETMODE: EPERM".into());
    let (_, v) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(v["screens"]["auto"]["sound_delay_ms"], 123.5);
    assert_eq!(v["screens"]["auto"]["picture_delay_ms"], 97.25);
    assert_eq!(v["screens"]["auto"]["picture_hold_ms"], 72.5);
    assert_eq!(v["console_error"], "KDSETMODE: EPERM");
    assert_eq!(v["screens"]["auto"]["ndi_color"], "UYVY_BGRA");
    assert_eq!(v["screens"]["auto"]["ndi_frame"], "1280x720");
    assert_eq!(v["screens"]["auto"]["ndi_bandwidth"], "preview");
    assert_eq!(v["screens"]["auto"]["output_format"], "YUYV");
    assert!(v["problems"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p.as_str().unwrap().contains("KDSETMODE: EPERM")));
}

#[tokio::test]
async fn a_valid_config_is_saved_and_applied_live() {
    let dir = tempfile::tempdir().unwrap();
    let (s, mut rx) = state(&dir);
    let mut cfg = Config::default();
    auto(&mut cfg).output.mode = "1920x1080@50".into();
    auto(&mut cfg).audio.gain_db = 24.0;
    let (code, v) = call(&s, "PUT", "/api/config", &cfg.to_json()).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(v["screens"]["auto"]["output"]["mode"], "1920x1080@50");
    assert!(rx.has_changed().unwrap(), "the pipelines are told");
    assert_eq!(*rx.borrow_and_update(), cfg);
    let saved = std::fs::read_to_string(dir.path().join("vdisplay.json")).unwrap();
    assert_eq!(Config::from_json(&saved).unwrap(), cfg);
    assert!(!dir.path().join("vdisplay.json.tmp").exists());
    let (code, v) = call(&s, "GET", "/api/config", "").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(v["screens"]["auto"]["audio"]["gain_db"], 24.0);
}

#[tokio::test]
async fn a_refused_config_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    let (code, v) = call(
        &s,
        "PUT",
        "/api/config",
        r#"{"version": 1, "output": {"mode": "1920x1080"}}"#,
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .starts_with("screens.auto.output.mode"),
        "{v}"
    );
    // vstack#159: only the service's own file may have what is not known
    let foreign = r#"{"version": 2, "screens": {"auto": {"video": {"sharpness": 3}}}}"#;
    let (code, v) = call(&s, "PUT", "/api/config", foreign).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let error = v["error"].as_str().unwrap();
    assert!(error.contains("unknown field `sharpness`"), "{v}");
    assert!(!rx.has_changed().unwrap());
    assert!(!dir.path().join("vdisplay.json").exists());
}

#[tokio::test]
async fn a_config_that_cannot_be_saved_is_not_applied() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, rx) = state(&dir);
    s.config_path = dir.path().join("missing-dir").join("vdisplay.json");
    let (code, v) = call(&s, "PUT", "/api/config", &Config::default().to_json()).await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(v["error"].as_str().unwrap().contains("not saved"), "{v}");
    assert!(!rx.has_changed().unwrap());
}

#[tokio::test(start_paused = true)]
async fn the_rates_follow_the_counters() {
    let counters = Arc::new(Counters::default());
    let rates = Arc::new(Mutex::new(Rates::default()));
    let window = Arc::new(Mutex::new(None));
    let task = tokio::spawn(run_rates(
        counters.clone(),
        rates.clone(),
        window.clone(),
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
    ));
    tokio::task::yield_now().await;
    // a frame right after start never reads as a rate over a microsecond window
    Counters::add(&counters.video_dropped, 1);
    tokio::task::yield_now().await;
    assert_eq!(rates.lock().unwrap().video_dropped_ps, 0.0);
    for second in 1..=crate::config::HEALTH_WINDOW_PERIODS {
        Counters::add(&counters.video_presented, 50);
        tokio::time::advance(STATUS_PERIOD).await;
        tokio::task::yield_now().await;
        let fps = rates.lock().unwrap().video_presented_fps;
        assert!((49.0..=51.0).contains(&fps), "{fps}");
        let w = *window.lock().unwrap();
        if second < crate::config::HEALTH_WINDOW_PERIODS {
            assert_eq!(w, None, "{second}");
        } else {
            let w = w.expect("a window after five seconds");
            assert!(
                (49.0..=51.0).contains(&w.rates.video_presented_fps),
                "{w:?}"
            );
            assert!((0.19..=0.21).contains(&w.rates.video_dropped_ps), "{w:?}");
        }
    }
    task.abort();
}

/// vstack#51: each period carries the draws noted in it (median, p99) and the process's page
/// faults per second; a period without a draw reads none.
#[tokio::test(start_paused = true)]
async fn the_rates_carry_the_draws_and_the_page_faults() {
    let counters = Arc::new(Counters::default());
    let rates = Arc::new(Mutex::new(Rates::default()));
    let window = Arc::new(Mutex::new(None));
    let task = tokio::spawn(run_rates(
        counters.clone(),
        rates.clone(),
        window.clone(),
        Arc::new(std::sync::atomic::AtomicBool::new(true)),
    ));
    tokio::task::yield_now().await;
    for us in [900, 1100, 1000] {
        counters.note_draw(Duration::from_micros(us));
    }
    // fresh pages touched in the period: the fault rate cannot read 0
    let touched: Vec<u8> = vec![1; 64 * 4096];
    std::hint::black_box(&touched);
    tokio::time::advance(STATUS_PERIOD).await;
    tokio::task::yield_now().await;
    let r = *rates.lock().unwrap();
    assert_eq!(
        (r.draw_median_us, r.draw_p99_us),
        (Some(1000.0), Some(1100.0))
    );
    assert!(r.minor_faults_ps > 0.0, "{r:?}");
    tokio::time::advance(STATUS_PERIOD).await;
    tokio::task::yield_now().await;
    let r = *rates.lock().unwrap();
    assert_eq!((r.draw_median_us, r.draw_p99_us), (None, None));
    task.abort();
}

#[tokio::test]
async fn the_websocket_sends_the_status() {
    use futures_util::StreamExt;
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    Counters::add(&counters(&s).video_presented, 3);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router(s)).await });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws"))
        .await
        .unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("a status within a period")
        .unwrap()
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
    assert_eq!(v["app"], "vdisplay");
    assert_eq!(v["screens"]["auto"]["totals"]["video_presented"], 3);
    server.abort();
}

#[tokio::test]
async fn concurrent_puts_leave_the_file_and_the_live_config_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    let puts = (0..8).map(|i| {
        let s = s.clone();
        let mut cfg = Config::default();
        auto(&mut cfg).audio.gain_db = i as f32;
        tokio::spawn(async move { call(&s, "PUT", "/api/config", &cfg.to_json()).await })
    });
    for p in puts.collect::<Vec<_>>() {
        assert_eq!(p.await.unwrap().0, StatusCode::OK);
    }
    let saved = std::fs::read_to_string(dir.path().join("vdisplay.json")).unwrap();
    assert_eq!(Config::from_json(&saved).unwrap(), *rx.borrow());
}

#[tokio::test]
async fn a_refused_start_config_shows_in_the_status_until_a_valid_put() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    *s.config_error.lock().unwrap() = Some("vdisplay.json: version 3".into());
    let (_, v) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(v["config_error"], "vdisplay.json: version 3");
    let (code, _) = call(&s, "PUT", "/api/config", r#"{"version": 3}"#).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    let (_, v) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(
        v["config_error"], "vdisplay.json: version 3",
        "a refused PUT keeps it"
    );
    call(&s, "PUT", "/api/config", &Config::default().to_json()).await;
    let (_, v) = call(&s, "GET", "/api/status", "").await;
    assert!(v["config_error"].is_null());
}

#[tokio::test]
async fn a_put_waits_for_the_one_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    let held = s.put_lock.clone().lock_owned().await;
    let s2 = s.clone();
    let put =
        tokio::spawn(
            async move { call(&s2, "PUT", "/api/config", &Config::default().to_json()).await },
        );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!put.is_finished(), "the PUT waits for the lock");
    assert!(
        !dir.path().join("vdisplay.json").exists(),
        "nothing saved meanwhile"
    );
    assert!(!rx.has_changed().unwrap());
    drop(held);
    assert_eq!(put.await.unwrap().0, StatusCode::OK);
    assert!(dir.path().join("vdisplay.json").exists());
}

#[test]
fn a_config_lives_in_its_parent_or_the_working_directory() {
    use std::path::Path;
    assert_eq!(
        config_dir(Path::new("/etc/vstack/vdisplay.json")),
        Path::new("/etc/vstack")
    );
    assert_eq!(config_dir(Path::new("vdisplay.json")), Path::new("."));
    assert_eq!(config_dir(Path::new("/")), Path::new("."));
}

#[tokio::test]
async fn the_websocket_closes_at_shutdown() {
    use futures_util::StreamExt;
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let running = s.running.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router(s)).await });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws"))
        .await
        .unwrap();
    running.store(false, Ordering::Relaxed);
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        // Status frames may still arrive first; the socket must then end with a Close frame,
        // not a drop or an error.
        while let Some(Ok(m)) = ws.next().await {
            if m.is_close() {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(ended, Ok(true), "the socket ends within a period");
    server.abort();
}

#[tokio::test]
async fn a_failed_save_leaves_no_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    // The target is a directory: the write succeeds, the rename over it fails.
    let target = dir.path().join("vdisplay.json");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("keep"), "x").unwrap();
    assert!(save(&target, &Config::default()).await.is_err());
    assert!(!dir.path().join("vdisplay.json.tmp").exists());
}

#[tokio::test]
async fn the_root_serves_the_page_or_names_the_api_and_other_paths_are_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let get = |uri: &'static str| {
        let s = s.clone();
        async move {
            let res = router(s)
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let code = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (code, bytes)
        }
    };
    let (code, body) = get("/").await;
    assert_eq!(code, StatusCode::OK);
    match page_file("index.html") {
        // a build with the page (the ui feature and Trunk's output): its index
        Some((mime, data)) => {
            assert_eq!(mime, "text/html");
            assert_eq!(&body[..], &data[..]);
        }
        None => assert_eq!(&body[..], NO_PAGE.as_bytes()),
    }
    assert_eq!(get("/index.html").await.1, body, "the same page by name");
    assert_eq!(get("/no-such-file.js").await.0, StatusCode::NOT_FOUND);
}

async fn call_with(
    s: &AppState,
    method: &str,
    uri: &str,
    body: &str,
    if_match: Option<&str>,
) -> (StatusCode, Option<String>, serde_json::Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(m) = if_match {
        req = req.header("if-match", m);
    }
    let res = router(s.clone())
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let code = res.status();
    let etag = res
        .headers()
        .get("etag")
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (code, etag, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_write_against_a_stale_revision_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    // two editors read the same revision
    let (_, tag, _) = call_with(&s, "GET", "/api/config", "", None).await;
    let tag = tag.expect("GET /api/config carries an ETag");
    assert_eq!(tag, Config::default().etag());
    let mut first = Config::default();
    auto(&mut first).audio.gain_db = 6.0;
    let (code, new_tag, _) =
        call_with(&s, "PUT", "/api/config", &first.to_json(), Some(&tag)).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        new_tag.as_deref(),
        Some(first.etag().as_str()),
        "the new revision"
    );
    // the second editor's write names the old revision: refused, nothing changes
    let mut second = Config::default();
    auto(&mut second).audio.gain_db = -6.0;
    let (code, _, v) = call_with(&s, "PUT", "/api/config", &second.to_json(), Some(&tag)).await;
    assert_eq!(code, StatusCode::PRECONDITION_FAILED);
    assert!(
        v["error"].as_str().unwrap().starts_with("config changed"),
        "{v}"
    );
    assert_eq!(rx.borrow().screens["auto"].audio.gain_db, 6.0);
    // without If-Match a write is taken as is
    let (code, _, _) = call_with(&s, "PUT", "/api/config", &second.to_json(), None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(rx.borrow().screens["auto"].audio.gain_db, -6.0);
}

#[tokio::test]
async fn the_sources_list_what_the_box_can_show_and_play() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let (code, v) = call(&s, "GET", "/api/sources", "").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(v["ndi"][0]["name"], "STRIH-SNV (program, seen by nstack)");
    assert_eq!(v["ndi"][0]["address"], "10.77.9.20:5961");
    assert_eq!(v["pcms"][0], "hdmi:CARD=PCH,DEV=0");
    assert!(v["cards"].as_array().unwrap().is_empty());
    assert!(v["errors"].as_array().unwrap().is_empty());
    // vstack#154: NDI's own once a screen uses it
    let mut c = s.config.borrow().clone();
    c.screens.get_mut("auto").unwrap().video.library = VideoLibrary::Sdk;
    s.config.send_replace(c);
    let (_, v) = call(&s, "GET", "/api/sources", "").await;
    assert_eq!(v["ndi"][0]["name"], "STRIH-SNV (program)");
}

#[tokio::test]
async fn if_match_star_passes_and_a_weak_tag_is_stale() {
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    let tag = Config::default().etag();
    let mut c = Config::default();
    auto(&mut c).audio.gain_db = 3.0;
    let (code, _, _) = call_with(
        &s,
        "PUT",
        "/api/config",
        &c.to_json(),
        Some(&format!("W/{tag}")),
    )
    .await;
    assert_eq!(code, StatusCode::PRECONDITION_FAILED);
    // a list: none of it current -> refused; the current tag among others -> taken
    let others = "\"0000000000000000\", \"1111111111111111\"";
    let (code, _, _) = call_with(&s, "PUT", "/api/config", &c.to_json(), Some(others)).await;
    assert_eq!(code, StatusCode::PRECONDITION_FAILED);
    let list = format!("\"0000000000000000\", {tag}");
    let mut d = Config::default();
    auto(&mut d).audio.gain_db = 1.0;
    let (code, _, _) = call_with(&s, "PUT", "/api/config", &d.to_json(), Some(&list)).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(rx.borrow().screens["auto"].audio.gain_db, 1.0);
    let (code, _, _) = call_with(&s, "PUT", "/api/config", &c.to_json(), Some("*")).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        rx.borrow().screens["auto"].audio.gain_db,
        3.0,
        "* takes whatever is current"
    );
}

#[test]
fn a_failed_listing_leaves_its_list_empty_and_says_why() {
    let card = crate::config::CardInfo {
        path: "/dev/dri/card0".into(),
        connectors: vec![],
    };
    let ok = sources_from(
        Ok(vec![crate::config::NdiSource {
            name: "CAM-2 (usb)".into(),
            address: None,
        }]),
        (vec!["default".into()], vec![]),
        (vec![card.clone()], vec![]),
    );
    assert_eq!(ok.ndi[0].name, "CAM-2 (usb)");
    assert_eq!(ok.pcms, ["default"]);
    assert_eq!(ok.cards, [card]);
    assert!(ok.errors.is_empty());
    let bad = sources_from(
        Err("ndi: no runtime".into()),
        (vec![], vec!["alsa: busy".into()]),
        (vec![], vec!["/dev/dri/card0: permission denied".into()]),
    );
    assert!(bad.ndi.is_empty() && bad.pcms.is_empty());
    assert_eq!(
        bad.errors,
        [
            "/dev/dri/card0: permission denied",
            "ndi: no runtime",
            "alsa: busy"
        ]
    );
}

#[tokio::test]
async fn repeated_if_match_lines_are_one_list() {
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    let tag = Config::default().etag();
    let mut c = Config::default();
    auto(&mut c).audio.gain_db = 2.0;
    let req = Request::builder()
        .method("PUT")
        .uri("/api/config")
        .header("if-match", "\"0000000000000000\"")
        .header("if-match", tag.as_str())
        .body(Body::from(c.to_json()))
        .unwrap();
    let res = router(s).oneshot(req).await.unwrap();
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "the second line names the current tag"
    );
    assert_eq!(rx.borrow().screens["auto"].audio.gain_db, 2.0);
}

#[tokio::test]
async fn listings_run_one_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _rx) = state(&dir);
    let running = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (r, m) = (running.clone(), most.clone());
    s.sources = Arc::new(move |_| {
        let now = r.fetch_add(1, Ordering::SeqCst) + 1;
        m.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(30));
        r.fetch_sub(1, Ordering::SeqCst);
        Sources::default()
    });
    let calls: Vec<_> = (0..4)
        .map(|_| {
            let s = s.clone();
            tokio::spawn(async move { call(&s, "GET", "/api/sources", "").await.0 })
        })
        .collect();
    for c in calls {
        assert_eq!(c.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(most.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_closed_listing_gate_answers_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    s.listing.close();
    let (code, v) = call(&s, "GET", "/api/sources", "").await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(v["error"], "shutting down");
}

#[tokio::test]
async fn a_dropped_listing_still_holds_its_turn_until_its_scan_ends() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _rx) = state(&dir);
    let running = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (r, m) = (running.clone(), most.clone());
    s.sources = Arc::new(move |_| {
        let now = r.fetch_add(1, Ordering::SeqCst) + 1;
        m.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        r.fetch_sub(1, Ordering::SeqCst);
        Sources::default()
    });
    let first = {
        let s = s.clone();
        tokio::spawn(async move { call(&s, "GET", "/api/sources", "").await })
    };
    until_scanning(&s).await;
    first.abort(); // the client went away mid-scan
    let (code, _) = call(&s, "GET", "/api/sources", "").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        most.load(Ordering::SeqCst),
        1,
        "the second scan waited for the first"
    );
}

#[tokio::test]
async fn a_wedged_listing_turns_the_next_away_after_its_wait() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _rx) = state(&dir);
    s.listing_wait = Duration::from_millis(50);
    // the scan is held until the test releases it: no race against a sleep
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Arc::new(Mutex::new(held));
    s.sources = Arc::new(move |_| {
        let _ = held.lock().unwrap().recv();
        Sources::default()
    });
    let first = {
        let s = s.clone();
        tokio::spawn(async move { call(&s, "GET", "/api/sources", "").await.0 })
    };
    until_scanning(&s).await;
    let busy = s
        .status()
        .listing_busy_s
        .expect("the first scan is running");
    assert!((0.0..5.0).contains(&busy), "{busy}");
    let res = router(s.clone())
        .oneshot(
            Request::builder()
                .uri("/api/sources")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers()["retry-after"], "1");
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .starts_with("an earlier listing"),
        "{v}"
    );
    release.send(()).unwrap();
    assert_eq!(first.await.unwrap(), StatusCode::OK);
    assert_eq!(s.status().listing_busy_s, None, "the scan ended");
}

#[test]
fn only_a_new_finder_waits_for_the_lan() {
    assert_eq!(ndi_wait_ms(true), 1500);
    assert_eq!(ndi_wait_ms(false), 0);
}

#[tokio::test]
async fn another_method_on_an_unknown_path_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let res = router(s)
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/confg")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

/// Wait (at most 2 s) until a listing's scan is running.
async fn until_scanning(s: &AppState) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while s.status().listing_busy_s.is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the scan never started"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_panicking_scan_clears_its_busy_mark() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _rx) = state(&dir);
    s.sources = Arc::new(|_| panic!("a device call failed hard"));
    let (code, _) = call(&s, "GET", "/api/sources", "").await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(s.status().listing_busy_s, None);
}

#[tokio::test]
async fn head_reads_the_root_like_get() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let res = router(s)
        .oneshot(
            Request::builder()
                .method("HEAD")
                .uri("/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_status_carries_the_run_and_the_services_own_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let (_, v) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(v["run_id"], "18f-7");
    assert_eq!(v["health"], "bad");
    assert_eq!(
        v["problems"],
        serde_json::json!(["auto: no NDI source connected (fleet default): nothing on the screen"])
    );
    counters(&s).set_source(Some("STRIH-SNV (program)".into()));
    let fine = Rates {
        video_received_fps: 50.0,
        video_presented_fps: 50.0,
        video_dropped_ps: 0.0,
        wall_apart_ps: 0.0,
        wall_late_ps: 0.0,
        audio_frames_ps: 50.0,
        audio_underruns_ps: 0.0,
        ..Default::default()
    };
    *screen(&s).window.lock().unwrap() = Some(crate::config::HealthWindow {
        secs: 5.0,
        rates: fine,
        av_offset_ms: 0.0,
    });
    let (_, v) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(
        (&v["health"], &v["problems"]),
        (&serde_json::json!("ok"), &serde_json::json!([]))
    );
}

#[test]
fn a_run_id_is_the_start_and_the_pid_in_hex() {
    assert_eq!(run_id(0x18f_0000_0000, 0x1a2b), "18f00000000-1a2b");
    assert_ne!(run_id(1, 2), run_id(1, 3));
    assert_ne!(run_id(1, 2), run_id(2, 2));
}

#[tokio::test]
async fn the_schema_is_the_configs() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let (code, v) = call(&s, "GET", "/api/schema", "").await;
    assert_eq!(code, StatusCode::OK);
    // the box's connectors are its screens (vstack#67)
    let names = ["HDMI-A-1".to_string(), "HDMI-A-2".to_string()];
    assert_eq!(v, crate::config::config_schema(&names));
    let item = &v["properties"]["screens"]["additionalProperties"];
    assert_eq!(
        item["properties"]["audio"]["properties"]["pcm"]["x-options"],
        "pcms"
    );
    assert_eq!(v["properties"]["screens"]["properties"]["HDMI-A-2"], *item);
}

#[test]
fn a_change_line_names_who_before_and_after() {
    let before = Config::default();
    let mut after = Config::default();
    auto(&mut after).audio.gain_db = 6.0;
    let p = std::path::Path::new("/etc/vstack/vdisplay.json");
    let line = change_line("10.77.8.5:51000 (dcontroller)", &before, &after, p);
    assert!(
        line.starts_with("api: config changed by 10.77.8.5:51000 (dcontroller), saved to /etc/vstack/vdisplay.json: before {"),
        "{line}"
    );
    assert!(line.contains("\"gain_db\":0.0"), "{line}");
    assert!(
        line.ends_with(&format!("after {}", serde_json::to_string(&after).unwrap())),
        "{line}"
    );
    let same = change_line("x", &before, &before, p);
    assert_eq!(
        same,
        format!(
            "api: config from x saved to /etc/vstack/vdisplay.json, unchanged: {}",
            serde_json::to_string(&before).unwrap()
        )
    );
}

#[test]
fn who_is_the_peer_and_the_client_or_says_it_is_unknown() {
    let mut ext = axum::http::Extensions::new();
    let mut h = axum::http::HeaderMap::new();
    assert_eq!(who(&ext, &h), "unknown peer");
    ext.insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
        [10, 77, 8, 5],
        51000,
    ))));
    assert_eq!(who(&ext, &h), "10.77.8.5:51000");
    h.insert(
        axum::http::header::USER_AGENT,
        "dcontroller/0.9".parse().unwrap(),
    );
    assert_eq!(who(&ext, &h), "10.77.8.5:51000 \"dcontroller/0.9\"");
    // a forged field stays inside its quotes, and a long name is cut
    h.insert(axum::http::header::USER_AGENT, "x\" saved".parse().unwrap());
    assert_eq!(who(&ext, &h), "10.77.8.5:51000 \"x\\\" saved\"");
    h.insert(
        axum::http::header::USER_AGENT,
        "a".repeat(500).parse().unwrap(),
    );
    assert_eq!(
        who(&ext, &h),
        format!("10.77.8.5:51000 {:?}", "a".repeat(USER_AGENT_MAX))
    );
}

#[tokio::test]
async fn a_put_is_applied_through_the_server_that_keeps_the_peer() {
    // the real serve path (into_make_service_with_connect_info): the PUT's extractors still take it
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router(s).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut cfg = Config::default();
    auto(&mut cfg).audio.gain_db = 3.0;
    let body = cfg.to_json();
    let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    conn.write_all(
        format!(
            "PUT /api/config HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut out = String::new();
    conn.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert_eq!(rx.borrow().screens["auto"].audio.gain_db, 3.0);
    server.abort();
}

/// vstack#51: the box's CPU set is saved and applied like any setting; the status carries the
/// set the process runs on and a refusal, which the service's verdict warns about.
#[tokio::test]
async fn the_cpu_set_is_saved_applied_and_its_refusal_warned() {
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    tokio::spawn(s.cpus.clone().follow(rx));
    let (_, v) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(v["cpus"], serde_json::json!([0, 1, 2, 3]));
    assert_eq!(v["cpus_error"], serde_json::Value::Null);
    assert_eq!(v["config"]["cpus"], serde_json::Value::Null);
    let mut cfg = Config {
        cpus: Some(vec![0, 1]),
        ..Config::default()
    };
    let (code, _) = call(&s, "PUT", "/api/config", &cfg.to_json()).await;
    assert_eq!(code, StatusCode::OK);
    let saved = crate::config::load(&s.config_path).unwrap();
    assert_eq!(saved.0.cpus, Some(vec![0, 1]));
    let until = |want: serde_json::Value| {
        let s = s.clone();
        async move {
            for _ in 0..200 {
                let (_, v) = call(&s, "GET", "/api/status", "").await;
                if v["cpus"] == want {
                    return v;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the status never showed cpus {want}")
        }
    };
    let v = until(serde_json::json!([0, 1])).await;
    assert_eq!(v["config"]["cpus"], serde_json::json!([0, 1]));
    // a set the kernel refuses: kept on 0-1, warned by name
    cfg.cpus = Some(vec![9]);
    call(&s, "PUT", "/api/config", &cfg.to_json()).await;
    let mut v = serde_json::Value::Null;
    for _ in 0..200 {
        (_, v) = call(&s, "GET", "/api/status", "").await;
        if !v["cpus_error"].is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(v["cpus"], serde_json::json!([0, 1]));
    let e = v["cpus_error"].as_str().unwrap();
    assert!(e.starts_with("cpus 9 refused (thread 1: "), "{e}");
    assert!(v["problems"].as_array().unwrap().iter().any(|p| p
        .as_str()
        .unwrap()
        .starts_with("CPU cores from the config not applied")));
    // a refused list is a 400 naming the field, and changes nothing
    let (code, body) = call(
        &s,
        "PUT",
        "/api/config",
        r#"{"version": 2, "cpus": [], "screens": {}}"#,
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().starts_with("cpus: empty"));
    // null goes back to the start set and clears the refusal
    cfg.cpus = None;
    call(&s, "PUT", "/api/config", &cfg.to_json()).await;
    let v = until(serde_json::json!([0, 1, 2, 3])).await;
    assert_eq!(v["cpus_error"], serde_json::Value::Null);
}

/// Now, ms since the epoch (the service stamps and windows by its own clock).
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[tokio::test]
async fn a_usage_batch_is_recorded_saved_and_summed_per_control() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let t = now_ms() - 1000;
    let body = format!(
        r#"{{"events":[{{"ts_ms":{t},"page":"/","control":"add","kind":"click"}},
            {{"ts_ms":{},"page":"/","control":"add","kind":"click"}},
            {{"ts_ms":{t},"page":"/","control":"config","kind":"submit"}}]}}"#,
        t + 5
    );
    let (code, done) = call(&s, "POST", "/api/ui-usage", &body).await;
    assert_eq!(code, StatusCode::OK, "{done}");
    assert_eq!(done, serde_json::json!({"recorded": 3, "dropped": 0}));
    // the file holds the whole log, read back by a new store (a restart)
    let saved = crate::usage::UsageStore::open(dir.path().join("ui-usage.json"));
    assert_eq!(saved.log().await, s.usage.log().await);
    let (code, sum) = call(&s, "GET", "/api/ui-usage/summary", "").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(sum["days"], 400, "the default window is everything kept");
    assert_eq!(sum["controls"][0]["control"], "add");
    assert_eq!(sum["controls"][0]["count"], 2);
    assert_eq!(sum["controls"][0]["days_used"], 1);
    assert_eq!(sum["controls"][0]["first_ms"], t);
    assert_eq!(sum["controls"][0]["last_ms"], t + 5);
    assert_eq!(sum["controls"][1]["control"], "config");
    assert_eq!(sum["controls"][1]["kind"], "submit");
    let (code, one) = call(&s, "GET", "/api/ui-usage/summary?days=1", "").await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(one["days"], 1);
}

#[tokio::test]
async fn a_bad_usage_batch_or_window_is_refused_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let seed = format!(
        r#"{{"events":[{{"ts_ms":{},"page":"/","control":"add","kind":"click"}}]}}"#,
        now_ms()
    );
    assert_eq!(
        call(&s, "POST", "/api/ui-usage", &seed).await.0,
        StatusCode::OK
    );
    let before = s.usage.log().await;
    let file = dir.path().join("ui-usage.json");
    let saved = std::fs::read(&file).unwrap();
    let (code, err) = call(
        &s,
        "POST",
        "/api/ui-usage",
        r#"{"events":[{"ts_ms":1,"page":"/","control":"a","kind":"hover"}]}"#,
    )
    .await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"], vdisplay_config::usage::BATCH_REFUSAL);
    assert_eq!(s.usage.log().await, before);
    assert_eq!(
        std::fs::read(&file).unwrap(),
        saved,
        "the file is untouched"
    );
    let (code, err) = call(&s, "GET", "/api/ui-usage/summary?days=0", "").await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"], vdisplay_config::usage::DAYS_REFUSAL);
}

#[tokio::test]
async fn a_usage_log_that_cannot_be_saved_answers_500_and_keeps_the_events() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _rx) = state(&dir);
    // the log's directory is missing: nothing to read, the save fails
    let target = dir.path().join("taken").join("ui-usage.json");
    s.usage = Arc::new(crate::usage::UsageStore::open(target.clone()));
    let body = format!(
        r#"{{"events":[{{"ts_ms":{},"page":"/","control":"add","kind":"click"}}]}}"#,
        now_ms()
    );
    let (code, err) = call(&s, "POST", "/api/ui-usage", &body).await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(err["error"].as_str().unwrap().contains("taken"), "{err}");
    assert_eq!(s.usage.log().await.controls.len(), 1, "kept in memory");
    assert!(!dir.path().join("taken").exists(), "nothing made");
}

#[tokio::test]
async fn a_usage_log_that_cannot_be_read_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let (mut s, _rx) = state(&dir);
    // a directory: reading it fails with something other than "not found"
    let target = dir.path().join("unreadable");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("inside"), "kept").unwrap();
    s.usage = Arc::new(crate::usage::UsageStore::open(target.clone()));
    let body = format!(
        r#"{{"events":[{{"ts_ms":{},"page":"/","control":"add","kind":"click"}}]}}"#,
        now_ms()
    );
    let (code, err) = call(&s, "POST", "/api/ui-usage", &body).await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        err["error"].as_str().unwrap().contains("until a restart"),
        "{err}"
    );
    assert_eq!(s.usage.log().await.controls.len(), 1, "kept in memory");
    assert_eq!(
        std::fs::read_to_string(target.join("inside")).unwrap(),
        "kept"
    );
    assert!(
        !dir.path().join("unreadable.tmp").exists(),
        "no save was tried"
    );
}

#[tokio::test]
async fn a_usage_body_over_the_bound_is_refused_unread() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let big = "x".repeat(vdisplay_config::usage::MAX_BODY_BYTES + 1);
    let req = Request::builder()
        .method("POST")
        .uri("/api/ui-usage")
        .body(Body::from(big))
        .unwrap();
    let res = router(s.clone()).oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(s.usage.log().await, Default::default());
}

#[tokio::test]
async fn an_unreadable_usage_log_is_moved_aside_and_the_log_starts_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ui-usage.json");
    std::fs::write(&path, "{not a log").unwrap();
    let store = crate::usage::UsageStore::open(path.clone());
    assert_eq!(store.log().await, Default::default());
    assert!(!path.exists());
    let bad: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("ui-usage.json.") && n.ends_with(".bad"))
        .collect();
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join(&bad[0])).unwrap(),
        "{not a log"
    );
    // the moved log does not freeze the store: a batch is saved
    let (s, _rx) = state(&dir);
    let s = AppState {
        usage: Arc::new(store),
        ..s
    };
    let body = format!(
        r#"{{"events":[{{"ts_ms":{},"page":"/","control":"add","kind":"click"}}]}}"#,
        now_ms()
    );
    assert_eq!(
        call(&s, "POST", "/api/ui-usage", &body).await.0,
        StatusCode::OK
    );
    assert!(path.exists());
    assert_eq!(
        crate::usage::bad_path(std::path::Path::new("/a/u.json"), 42),
        std::path::PathBuf::from("/a/u.json.42.bad")
    );
    let missing = crate::usage::UsageStore::open(dir.path().join("none.json"));
    assert_eq!(missing.log().await, Default::default());
}

#[tokio::test]
async fn an_empty_or_too_old_usage_batch_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    for body in [
        r#"{"events":[]}"#.to_string(),
        format!(
            r#"{{"events":[{{"ts_ms":{},"page":"/","control":"add","kind":"click"}}]}}"#,
            now_ms() - 401 * vdisplay_config::usage::DAY_MS
        ),
    ] {
        let (code, done) = call(&s, "POST", "/api/ui-usage", &body).await;
        assert_eq!(code, StatusCode::OK, "{done}");
        assert_eq!(done, serde_json::json!({"recorded": 0, "dropped": 0}));
    }
    assert!(!dir.path().join("ui-usage.json").exists(), "no write");
}

/// vstack#76: dcontroller's body (a vdisplay-config from before v0.1.46) still carries
/// `"dante_channel": null`; the PUT is taken and the saved file no longer has the key.
#[tokio::test]
async fn a_put_with_the_retired_null_dante_channel_is_taken_and_not_saved_back() {
    let dir = tempfile::tempdir().unwrap();
    let (s, rx) = state(&dir);
    let mut v = serde_json::to_value(Config::default()).unwrap();
    v["screens"]["auto"]["audio"]["dante_channel"] = serde_json::Value::Null;
    v["screens"]["auto"]["audio"]["gain_db"] = 2.0.into();
    let (code, _) = call(&s, "PUT", "/api/config", &v.to_string()).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(rx.borrow().screens["auto"].audio.gain_db, 2.0);
    let file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&s.config_path).unwrap()).unwrap();
    let audio = &file["screens"]["auto"]["audio"];
    assert_eq!(audio["gain_db"], 2.0, "{file}");
    assert!(audio.get("dante_channel").is_none(), "{file}");
}

/// vstack#75 §2: the status declares contract 2 and the machine from mediabox's identity file,
/// read on each status (mediabox may write it later); none without the file, a warn when it is
/// refused.
#[tokio::test]
async fn the_status_names_the_contract_and_the_machine_from_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let (_, st) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(st["contract"], 2);
    assert_eq!(st["machine"], serde_json::Value::Null);
    assert_eq!(st["machine_error"], serde_json::Value::Null);
    assert_eq!(st["switchable"], true);
    std::fs::write(
        &s.machine_path,
        r#"{"name": "mediabox-besiedka-snv", "venue": "snv", "addresses": ["10.77.7.27", "127.0.0.1"]}"#,
    )
    .unwrap();
    let (_, st) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(
        st["machine"],
        serde_json::json!({"name": "mediabox-besiedka-snv", "addresses": ["10.77.7.27"]})
    );
    std::fs::write(&s.machine_path, r#"{"addresses": []}"#).unwrap();
    let (_, st) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(st["machine"], serde_json::Value::Null);
    let problems = st["problems"].to_string();
    assert!(
        problems.contains("machine identity not read") && problems.contains("missing field"),
        "{problems}"
    );
    // a path that is no file (a directory) is an error, not "none"
    let (m, e) = read_machine(dir.path());
    assert!(m.is_none() && e.is_some());
}

/// vstack#75 §3: `PUT /api/state` turns the service off and on: 202 and the status read back,
/// saved first (off survives a restart), every screen and receiver stopped while off (no
/// output, no sound device, no NDI receiver) and brought back on; a dark screen is ok while off.
#[tokio::test]
async fn the_state_turns_every_screen_off_and_on_and_is_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    let told = Arc::new(Mutex::new(Vec::new()));
    let t = told.clone();
    let s = AppState {
        on_power: Arc::new(move |p| t.lock().unwrap().push(p)),
        ..s
    };
    let (_, st) = call(&s, "GET", "/api/status", "").await;
    assert_eq!(st["state"], "on");
    assert_eq!(s.screens.running().len(), 1);
    let (code, st) = call(&s, "PUT", "/api/state", r#"{"state": "off"}"#).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(st["state"], "off");
    assert!(s.screens.running().is_empty(), "no screen runs while off");
    assert!(
        s.screens.receivers().is_empty(),
        "no receiver runs while off"
    );
    assert_eq!(st["screens"]["auto"]["enabled"], false);
    assert_eq!(st["health"], "ok", "{st}");
    assert_eq!(
        std::fs::read_to_string(&s.state_path).unwrap(),
        r#"{"state":"off"}"#
    );
    assert_eq!(
        read_state(&s.state_path),
        (crate::config::rig::PowerState::Off, None)
    );
    // a config PUT while off is saved and kept, nothing starts (applied by `follow` as the
    // service does)
    let follow = tokio::spawn(s.screens.clone().follow(s.config.subscribe()));
    let mut cfg = Config::default();
    auto(&mut cfg).video.ndi_source = Some("STRIH-SNV (program)".into());
    let (code, _) = call(&s, "PUT", "/api/config", &cfg.to_json()).await;
    assert_eq!(code, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(s.screens.running().is_empty());
    follow.abort();
    // a config saved but not applied yet (no `follow` now): on brings back that one
    auto(&mut cfg).video.ndi_source = Some("STRIH-SNV (interkom)".into());
    let (code, _) = call(&s, "PUT", "/api/config", &cfg.to_json()).await;
    assert_eq!(code, StatusCode::OK);
    // on: the config the API holds comes back
    let (code, st) = call(&s, "PUT", "/api/state", r#"{"state":"on"}"#).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(st["state"], "on");
    assert_eq!(s.screens.running().len(), 1);
    assert_eq!(
        s.screens.receivers()[0].source.as_deref(),
        Some("STRIH-SNV (interkom)")
    );
    assert_eq!(st["screens"]["auto"]["enabled"], true);
    use crate::config::rig::PowerState::{Off, On};
    // told before the answer, in the order the changes came
    assert_eq!(*told.lock().unwrap(), vec![Off, On]);
}

/// vstack#75 §3: a body other than on/off is 400 and changes nothing; a change while another
/// runs is 409 (nothing queues); a state that cannot be saved is not applied and is named.
#[tokio::test]
async fn a_bad_or_concurrent_or_unsaved_state_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (s, _rx) = state(&dir);
    for bad in [r#"{"state": "standby"}"#, "", r#"{"state":"off","x":1}"#] {
        let (code, body) = call(&s, "PUT", "/api/state", bad).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{bad}");
        assert!(body["error"].as_str().unwrap().starts_with("state: "));
    }
    assert!(!s.state_path.exists());
    let held = s.put_lock.clone().lock_owned().await;
    let (code, body) = call(&s, "PUT", "/api/state", r#"{"state":"off"}"#).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("another change"));
    drop(held);
    assert_eq!(s.screens.power(), crate::config::rig::PowerState::On);
    // a state file that cannot be written: refused, the service stays on, the status says why
    let s = AppState {
        state_path: dir.path().join("missing-dir").join("state.json"),
        ..s
    };
    let (code, body) = call(&s, "PUT", "/api/state", r#"{"state":"off"}"#).await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body["error"].as_str().unwrap().contains("state not saved"));
    assert_eq!(s.screens.power(), crate::config::rig::PowerState::On);
    let (_, st) = call(&s, "GET", "/api/status", "").await;
    assert!(st["problems"]
        .to_string()
        .contains("on/off state: state not saved"));
}

/// vstack#75: the saved state is read at start: none = on; an unreadable or refused file =
/// on, with why.
#[test]
fn the_saved_state_reads_off_or_on_with_why() {
    use crate::config::rig::PowerState::{Off, On};
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("state.json");
    assert_eq!(read_state(&p), (On, None));
    std::fs::write(&p, r#"{"state":"off"}"#).unwrap();
    assert_eq!(read_state(&p), (Off, None));
    std::fs::write(&p, "garbage").unwrap();
    let (power, e) = read_state(&p);
    assert_eq!(power, On);
    assert!(e.unwrap().contains("refused, running on"));
    let (power, e) = read_state(dir.path());
    assert_eq!(power, On);
    assert!(e.unwrap().contains("not read, running on"));
}

/// vstack#75 §5: each applied on/off is logged with its caller, before and after.
#[test]
fn a_state_change_line_names_who_before_and_after() {
    use crate::config::rig::PowerState::{Off, On};
    let p = std::path::Path::new("/var/lib/vdisplay/state.json");
    assert_eq!(
        state_line("10.77.9.25:6000 \"dcontroller\"", On, Off, p),
        "api: state changed by 10.77.9.25:6000 \"dcontroller\", saved to /var/lib/vdisplay/state.json: on -> off"
    );
    assert_eq!(
        state_line("x", Off, Off, p),
        "api: state from x saved to /var/lib/vdisplay/state.json, unchanged: off"
    );
}
