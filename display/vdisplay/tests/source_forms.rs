//! vstack#170: a source comes in the library's own form, one with alpha as the UYVY that it is. A source
//! that has no such form here (single fields) is asked for once more, converted. The input's loop itself,
//! over a stand-in library.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vdisplay::config::{ScreenConfig, VideoBandwidth, VideoLibrary, VideoSettings};
use vdisplay::counters::Counters;
use vdisplay::libraries::Libraries;
use vdisplay::pipeline::{assign, run_feed, Owner, Shared, Sink, Sinks};

/// Two sources of 8x4 pixels. In its own form (100) the library gives the one as UYVA and the other as
/// single fields, and converted (1) the other as whole pictures. `asked` gets a line for each receiver.
const LIBRARY: &str = r#"
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
typedef struct { const char *name, *url; } source;
typedef struct { source from; int color, bandwidth; } settings;
typedef struct {
    int width, height; uint32_t fourcc; int rate_n, rate_d; float aspect; int format;
    int64_t timecode; uint8_t *data; int stride; const char *metadata; int64_t time;
} picture;
static source SOURCES[] = { { "TEST (alpha)", 0 }, { "TEST (fields)", 0 } };
static uint8_t DATA[8 * 4 * 4];
static int alpha, fields;
int NDIlib_initialize(void) { return 1; }
void *NDIlib_find_create_v2(void *s) { return DATA; }
int NDIlib_find_wait_for_sources(void *f, uint32_t ms) { return 1; }
const source *NDIlib_find_get_current_sources(void *f, uint32_t *n) {
    usleep(5000);
    *n = 2;
    return SOURCES;
}
void *NDIlib_recv_create_v3(settings *s) {
    alpha = strstr(s->from.name, "alpha") != 0;
    FILE *log = fopen(ASKED, "a");
    fprintf(log, "%s %d\n", alpha ? "alpha" : "fields", s->color);
    fclose(log);
    fields = !alpha && s->color == 100;
    return DATA;
}
int NDIlib_recv_capture_v3(void *r, picture *p, void *a, void *m, uint32_t ms) {
    usleep(10000);
    memset(p, 0, sizeof *p);
    p->width = 8; p->height = 4; p->stride = 8 * 2; p->data = DATA;
    memcpy(&p->fourcc, alpha ? "UYVA" : "UYVY", 4);
    p->rate_n = 30; p->rate_d = 1; p->format = fields ? 2 : 1;
    return 1;
}
"#;

const NOT_USED: [&str; 12] = [
    "destroy",
    "send_create",
    "send_destroy",
    "send_send_video_v2",
    "send_send_video_async_v2",
    "send_send_audio_v3",
    "send_get_no_connections",
    "find_destroy",
    "recv_destroy",
    "recv_free_video_v2",
    "recv_free_audio_v3",
    "recv_send_metadata",
];

fn build(folder: &Path) {
    let mut code = format!("#define ASKED {:?}\n{LIBRARY}", folder.join("asked"));
    code += "void nstack_log(void* tell, void* user) {}\n";
    code += "void NDIlib_recv_get_performance(void* r, void* total, void* dropped) {}\n";
    for name in NOT_USED {
        code += &format!("int NDIlib_{name}(void) {{ return 0; }}\n");
    }
    let source = folder.join("library.c");
    std::fs::write(&source, code).unwrap();
    let made = std::process::Command::new("cc")
        .args(["-w", "-shared", "-fPIC", "-o"])
        .args([&folder.join("libnstack.so"), &source])
        .status();
    assert!(made.expect("cc, which cargo needs too").success());
}

/// Receives `source` for a screen that scans out YUV until 20 pictures came, and gives what the receiver
/// asked for at the end and what the library was asked for in all.
fn received(source: &str, folder: &Path) -> (Option<(&'static str, VideoBandwidth)>, String) {
    let _ = std::fs::remove_file(folder.join("asked"));
    let (_config, config) = tokio::sync::watch::channel(ScreenConfig::default());
    let sinks = Arc::new(Sinks::default());
    let sink = Arc::new(Sink {
        key: "HDMI-A-1".into(),
        owner: Owner::default(),
        config,
        shared: Arc::new(Shared::default()),
        arrivals: Arc::default(),
        queue: Arc::default(),
        counters: Arc::new(Counters::default()),
    });
    assign(&sink, 1);
    sink.shared.output_opened(true);
    sinks.set(vec![sink.clone()]);
    let video = VideoSettings {
        ndi_source: Some(source.into()),
        library: VideoLibrary::Nstack,
        ..VideoSettings::default()
    };
    let running = Arc::new(AtomicBool::new(true));
    let runs = Arc::clone(&running);
    let libraries = Libraries::new(folder.join("mark"));
    let feed = std::thread::spawn(move || {
        let library = &libraries.receiver(video.library);
        run_feed(1, video, library, sinks, Arc::new(Mutex::new(None)), runs);
    });
    let begun = Instant::now();
    while sink.counters.totals().video_received < 20 && begun.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let asked_last = sink.counters.receive();
    let pictures = sink.counters.totals().video_received;
    running.store(false, Ordering::Relaxed);
    feed.join().unwrap();
    assert!(pictures >= 20, "{pictures} pictures of {source}");
    let asked = std::fs::read_to_string(folder.join("asked")).unwrap();
    (asked_last, asked)
}

#[test]
fn a_source_with_alpha_comes_as_it_is_and_one_with_single_fields_converted() {
    let folder = tempfile::tempdir().unwrap();
    build(folder.path());
    // the one test of this file: nobody else reads it now
    std::env::set_var("NSTACK_DIR", folder.path());

    let full = |color| Some((color, VideoBandwidth::Full));
    let alpha = received("TEST (alpha)", folder.path());
    assert_eq!(alpha, (full("UYVY_UYVA"), "alpha 100\n".into()));
    let fields = received("TEST (fields)", folder.path());
    assert_eq!(
        fields,
        (full("UYVY_BGRA"), "fields 100\nfields 1\n".into()),
        "asked once more, and then it stays"
    );
}
