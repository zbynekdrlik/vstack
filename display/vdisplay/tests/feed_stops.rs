//! A receiver that is stopped while it looks for its source stops looking (vstack#154): a service
//! switched off sends nothing to the network. The library is a stand-in that finds nobody.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vdisplay::config::{ScreenConfig, VideoLibrary, VideoSettings};
use vdisplay::counters::Counters;
use vdisplay::pipeline::{run_feed, Owner, Shared, Sink, Sinks, OUTPUT_WAIT};

const LIBRARY: &str = r#"
#include <unistd.h>
int finder;
int NDIlib_initialize(void) { return 1; }
void* NDIlib_find_create_v2(void* settings) { return &finder; }
void NDIlib_find_destroy(void* finder) {}
int NDIlib_find_wait_for_sources(void* finder, unsigned ms) { usleep(ms * 1000); return 0; }
void* NDIlib_find_get_current_sources(void* finder, unsigned* count) { *count = 0; return 0; }
void nstack_log(void* tell, void* user) {}
"#;

const NOT_CALLED: [&str; 14] = [
    "NDIlib_destroy",
    "NDIlib_send_create",
    "NDIlib_send_destroy",
    "NDIlib_send_send_video_v2",
    "NDIlib_send_send_video_async_v2",
    "NDIlib_send_send_audio_v3",
    "NDIlib_send_get_no_connections",
    "NDIlib_recv_create_v3",
    "NDIlib_recv_destroy",
    "NDIlib_recv_capture_v3",
    "NDIlib_recv_free_video_v2",
    "NDIlib_recv_free_audio_v3",
    "NDIlib_recv_send_metadata",
    "NDIlib_recv_get_performance",
];

fn build(folder: &Path) {
    let mut code = String::from(LIBRARY);
    for name in NOT_CALLED {
        code += &format!("int {name}(void) {{ return 0; }}\n");
    }
    let source = folder.join("library.c");
    std::fs::write(&source, code).unwrap();
    let made = std::process::Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .args([&folder.join("libnstack.so"), &source])
        .status();
    assert!(made.expect("cc, which cargo needs too").success());
}

#[test]
fn a_receiver_stopped_while_it_looks_for_its_source_stops_looking() {
    let folder = tempfile::tempdir().unwrap();
    build(folder.path());
    // the one test of this file: nobody else reads it now
    std::env::set_var("NSTACK_DIR", folder.path());

    let (_config, config) = tokio::sync::watch::channel(ScreenConfig::default());
    let sinks = Arc::new(Sinks::default());
    sinks.set(vec![Arc::new(Sink {
        key: "HDMI-A-1".into(),
        owner: Owner::default(),
        config,
        shared: Arc::new(Shared::default()),
        arrivals: Arc::default(),
        queue: Arc::default(),
        counters: Arc::new(Counters::default()),
    })]);
    let video = VideoSettings {
        ndi_source: Some("NOBODY (x)".into()),
        library: VideoLibrary::Nstack,
        ..VideoSettings::default()
    };
    let running = Arc::new(AtomicBool::new(true));
    let runs = Arc::clone(&running);
    let feed = std::thread::spawn(move || {
        run_feed(1, video, sinks, Arc::new(Mutex::new(None)), runs);
    });
    // it waits for the screen's format first, which here nobody tells
    std::thread::sleep(OUTPUT_WAIT + Duration::from_millis(1500));
    assert!(!feed.is_finished());
    let stopped = Instant::now();
    running.store(false, Ordering::Relaxed);
    feed.join().unwrap();
    let took = stopped.elapsed();
    // one look at the sources, a second, and the pause after it; the whole search is ten
    assert!(took < Duration::from_secs(5), "{took:?}");
}
