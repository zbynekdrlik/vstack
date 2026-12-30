//! vstack#154: the monitor's receiver over a stand-in for the library, by the thread of layout 3's tiles,
//! which needs no screen.

use super::*;
use crate::ndi_library_choice::CRASHES_WITHIN;
use crate::start_mark::{End, StartMark};
use av_ndi::library::NdiLibrary as Library;
use std::path::Path;

/// A library in place of nstack: one source, "TEST (monitor)", whose pictures are all [`GREY`]. A file
/// beside it takes something away: `gone` the source, `no-receiver` the receiver, `dark` the pictures. In `<file>.log` it
/// says whether the mark stood at each receiver's start, at its first picture and at its second.
fn stand_in(folder: &Path) {
    let file = OURS;
    let mut code = format!(
        r#"
        #include <stdint.h>
        #include <stdio.h>
        #include <string.h>
        #include <unistd.h>
        #define HERE(name) (access("{here}/" name, F_OK) == 0)
        typedef struct {{ const char *name, *url; }} source;
        typedef struct {{
            int width, height; uint32_t fourcc; int rate_n, rate_d; float aspect; int format;
            int64_t timecode; uint8_t *data; int stride; const char *metadata; int64_t time;
        }} picture;
        static source SOURCE = {{ "TEST (monitor)", 0 }};
        static uint8_t DATA[64 * 36 * 4];
        static int pictures;
        static void note(const char *what) {{
            FILE *log = fopen("{here}/{file}.log", "a");
            fprintf(log, "%s%s\n", what, HERE("mark") ? " marked" : "");
            fclose(log);
        }}
        static void tell(const char *file, const char *how, const char *what) {{
            char path[4096];
            snprintf(path, sizeof path, "{here}/%s", file);
            FILE *to = fopen(path, how);
            fputs(what, to);
            fclose(to);
        }}
        const source *NDIlib_find_get_current_sources(void *f, uint32_t *n) {{
            usleep(5000);
            *n = !HERE("gone");
            return &SOURCE;
        }}
        void *NDIlib_recv_create_v3(void *settings) {{
            note("start");
            char colour[12];
            snprintf(colour, sizeof colour, "%d", *(int *)((char *)settings + 16));
            tell("colour", "w", colour);
            pictures = 0;
            return HERE("no-receiver") ? 0 : DATA;
        }}
        static int look(picture *p) {{
            if (HERE("dark")) return 0;
            if (!HERE("still") && ++pictures <= 2) note(pictures == 1 ? "first" : "second");
            memset(p, 0, sizeof *p);
            memset(DATA, {GREY}, sizeof DATA);
            p->width = 64; p->height = 36; p->stride = 64 * 4; p->data = DATA;
            memcpy(&p->fourcc, "BGRX", 4);
            p->rate_n = 30; p->rate_d = 1; p->format = 1;
            p->timecode = pictures;
            return 1;
        }}
        int NDIlib_recv_capture_v3(void *r, picture *p, void *a, void *m, uint32_t ms) {{
            usleep(5000);
            tell("queue", "a", ".");
            return look(p);
        }}
        void *NDIlib_framesync_create(void *r) {{ return r; }}
        void NDIlib_framesync_capture_video(void *s, picture *p, int format) {{
            tell("asked", "a", ".");
            memset(p, 0, sizeof *p);
            look(p);
        }}
        "#,
        here = folder.display()
    );
    for name in [
        "initialize",
        "destroy",
        "send_create",
        "send_destroy",
        "send_send_video_v2",
        "send_send_video_async_v2",
        "send_send_audio_v3",
        "send_get_no_connections",
        "find_create_v2",
        "find_destroy",
        "find_wait_for_sources",
        "recv_destroy",
        "recv_free_video_v2",
        "recv_free_audio_v3",
        "recv_send_metadata",
        "recv_get_performance",
        "framesync_destroy",
        "framesync_free_video",
    ] {
        code += &format!("long NDIlib_{name}(void) {{ return 1; }}\n");
    }
    let source = folder.join(file).with_extension("c");
    std::fs::write(&source, code).unwrap();
    let made = std::process::Command::new("cc")
        .args(["-w", "-shared", "-fPIC", "-o"])
        .args([&folder.join(file), &source])
        .status();
    assert!(made.expect("cc, which cargo needs too").success());
}

fn until(mut what: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !what() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    }
}

const GREY: u8 = 200;
const OURS: &str = "libnstack.so";

struct Bench {
    dir: tempfile::TempDir,
    feed: Feed,
    running: AtomicBool,
    want: Mutex<Option<Layout>>,
    tiles: Mailbox,
}

impl Bench {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("NSTACK_DIR", dir.path());
        stand_in(dir.path());
        let mark = StartMark::new(End::Monitor, dir.path().join("mark"));
        Self {
            feed: Feed {
                config: NdiDisplayConfig {
                    source_name: "TEST (monitor)".to_string(),
                    find_timeout_secs: 60,
                    ..NdiDisplayConfig::default()
                },
                library: Arc::new(NdiLibraryChoice::only_nstack(Arc::new(mark))),
            },
            dir,
            running: AtomicBool::new(true),
            want: Mutex::new(Some(preview_layout::layout(1920, 1080))),
            tiles: Mailbox::default(),
        }
    }

    /// Does `what` while the tiles are received.
    fn run(&self, what: impl FnOnce()) {
        std::thread::scope(|s| {
            s.spawn(|| run_tile_feed(&self.feed, &self.running, &self.want, &self.tiles));
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(what));
            self.running.store(false, Ordering::Relaxed);
            done.unwrap();
        });
    }

    /// The receiver ends, as when layout 3 goes, `then` happens, and it comes again.
    fn reconnect(&self, then: impl FnOnce()) {
        let lay = self.want.lock().unwrap().take();
        std::thread::sleep(Duration::from_millis(300));
        then();
        *self.want.lock().unwrap() = lay;
    }

    /// Waits for new tiles with the source's picture.
    fn shows(&self) {
        let (begun, mut seen, mut row) = (Instant::now(), 0, Vec::new());
        let mut brightest = None;
        // not one from before
        self.tiles.take_newer(&mut seen, &mut row);
        while brightest != Some(GREY) {
            assert!(begun.elapsed() < Duration::from_secs(20), "{brightest:?}");
            std::thread::sleep(Duration::from_millis(10));
            if self.tiles.take_newer(&mut seen, &mut row) {
                brightest = row.iter().step_by(4).copied().max();
            }
        }
    }

    fn put(&self, file: &str) {
        std::fs::write(self.dir.path().join(file), "").unwrap();
    }

    fn remove(&self, file: &str) {
        std::fs::remove_file(self.dir.path().join(file)).unwrap();
    }

    /// The pictures that the library was asked for, each of which it would decode.
    fn asked(&self) -> usize {
        self.told("asked").len()
    }

    fn told(&self, file: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(file)).unwrap_or_default()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join(format!("{OURS}.log"))).unwrap_or_default()
    }

    /// Waits until the library is said not to be usable, and gives the reason. Nothing is used then.
    fn refused(&self) -> String {
        until(|| self.feed.library.problem().is_some());
        match self.feed.library.now() {
            (None, Some(why)) => why,
            other => panic!("{other:?}"),
        }
    }
}

/// The interkom without a library has no picture to show: the monitors are looked at all the same, at
/// each try (review of vstack#207).
#[test]
fn a_monitor_is_seen_while_there_is_no_library() {
    let b = Bench::new();
    b.remove(OURS);
    let drm = tempfile::tempdir().unwrap();
    let monitor = drm.path().join("card0-HDMI-A-1");
    std::fs::create_dir(&monitor).unwrap();
    std::fs::write(monitor.join("status"), "connected").unwrap();
    std::fs::write(monitor.join("enabled"), "enabled").unwrap();
    let status = DisplayStatus::default();
    let running = Arc::new(AtomicBool::new(true));
    let tap = PreviewTap::new(crate::preview_tap::PreviewSwitch::new());
    std::thread::scope(|s| {
        s.spawn(|| {
            let connectors = drm.path().to_str().unwrap();
            let preview = Preview::new("/no/such/fb", connectors, &status);
            run_preview(preview, b.feed.clone(), &running, &tap);
        });
        let begun = Instant::now();
        let seen = || status.snapshot(Instant::now()).connected();
        while !seen() && begun.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let seen = seen();
        running.store(false, Ordering::Relaxed);
        assert!(seen);
    });
    assert!(b.feed.library.problem().is_some());
}

/// vstack#207: a monitor of another size gets its tiles from the receiver that runs.
#[test]
fn the_tiles_are_cut_anew_for_a_monitor_of_another_size() {
    let b = Bench::new();
    b.run(|| {
        b.shows();
        for (w, h) in [(1280, 720), (1920, 1080)] {
            let lay = preview_layout::layout(w, h);
            *b.want.lock().unwrap() = Some(lay);
            let bytes = tile_row_stride(&lay) * lay.tile_row.h as usize;
            let (mut seen, mut row) = (0, Vec::new());
            until(|| {
                b.tiles.take_newer(&mut seen, &mut row);
                row.len() == bytes && row.iter().step_by(4).max() == Some(&GREY)
            });
        }
    });
    assert_eq!(b.log().matches("start").count(), 1, "{}", b.log());
}

/// vstack#205: the tiles decoded all 30 pictures a second and had each converted whole to BGRX, a third
/// of a core of the camera's box. Taken from the queue every 100 ms a picture would be the oldest one
/// there, up to a third of a second late.
#[test]
fn the_tiles_ask_for_the_picture_there_is_ten_times_a_second_and_for_no_conversion() {
    let b = Bench::new();
    b.run(|| {
        b.shows();
        let (before, begun) = (b.asked(), Instant::now());
        std::thread::sleep(Duration::from_secs(1));
        let asked = b.asked() - before;
        let most = begun.elapsed().as_millis() as usize / 100 + 1;
        assert!((3..=most).contains(&asked), "{asked} of {most}");
    });
    // UYVY_BGRA, Processing.NDI.Recv.h
    assert_eq!(b.told("colour"), "1");
    assert_eq!(b.told("queue"), "");
}

/// A source that went away leaves its last picture in the library, which gives it again and again.
#[test]
fn tiles_that_stand_still_for_ten_seconds_connect_anew() {
    let b = Bench::new();
    b.run(|| {
        b.shows();
        b.put("still");
        until(|| b.log().matches("start").count() == 2);
        b.remove("still");
        b.shows();
    });
}

/// Without its file there is no picture on the monitor, the reason is known, and it comes when the file
/// does.
#[test]
fn a_library_that_is_not_there_is_tried_until_it_is() {
    let b = Bench::new();
    b.remove(OURS);
    b.run(|| {
        assert!(b.refused().contains("nstack was not found"));
        stand_in(b.dir.path());
        b.shows();
        assert_eq!(b.feed.library.now(), (Some(Library::Nstack), None));
    });
}

/// Review of v2.3.0: each try every 5 s said that the monitor connects with nstack, which is not there.
#[test]
fn a_library_that_is_not_there_is_in_the_log_once() {
    let b = Bench::new();
    b.remove(OURS);
    let out = tempfile::NamedTempFile::new().unwrap();
    let to = out.reopen().unwrap();
    let journal = tracing_subscriber::fmt()
        .with_env_filter("info")
        .with_writer(move || to.try_clone().unwrap())
        .finish();
    let (mut resolution, mut strih) = (None, None);
    let mut tried = || {
        let to = connect_preview_receiver(
            &b.feed,
            RecvColor::default(),
            &b.running,
            None,
            &mut resolution,
            &mut strih,
        );
        assert!(to.is_err());
        std::fs::read_to_string(out.path()).unwrap()
    };
    let said = tracing::subscriber::with_default(journal, || {
        let first = tried();
        assert_eq!((tried(), tried()), (first.clone(), first.clone()));
        first
    });
    assert!(said.contains("nstack cannot be used"), "{said}");
}

/// Review of v1.9.45: a library that crashes when it begins to receive did so at every start of the
/// camera, because only its loading was marked. Review of PR #165: or just after its first picture.
#[test]
fn the_mark_stands_until_a_library_gave_pictures_for_a_while() {
    let b = Bench::new();
    let mark = b.dir.path().join("mark");
    let connects = |n: usize| {
        until(|| b.log().matches("second").count() >= n);
    };
    b.run(|| {
        connects(1);
        let marked = "start marked\nfirst marked\nsecond marked\n";
        assert_eq!(b.log(), marked);
        until(|| !mark.exists());
        // it can receive: no mark for the next one
        b.reconnect(|| {});
        connects(2);
        assert_eq!(b.log(), format!("{marked}start\nfirst\nsecond\n"));
    });
    assert!(!mark.exists());
}

/// The strih's picture on the whole monitor comes another way than the tiles.
#[test]
fn whole_pictures_end_the_mark_too() {
    let b = Bench::new();
    let mark = b.dir.path().join("mark");
    let (mut resolution, mut strih) = (None, None);
    let connected = connect_preview_receiver(
        &b.feed,
        RecvColor::default(),
        &b.running,
        None,
        &mut resolution,
        &mut strih,
    );
    let mut receiver = connected.unwrap();
    assert!(mark.exists());
    assert_eq!(receiver.source_name(), "TEST (monitor)");
    let picture = receiver.frame(100).unwrap().unwrap();
    assert_eq!((picture.width, picture.height), (64, 36));
    assert!(picture.data.contains(&GREY));
    let begun = Instant::now();
    while mark.exists() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        receiver.frame(100).unwrap();
    }
    assert!(begun.elapsed() > CRASHES_WITHIN / 2);
}

/// Review of v1.9.45: a source that is there and sends nothing kept the mark up for ever, and whatever
/// ended vcapture then was blamed on the library.
#[test]
fn the_mark_does_not_stand_for_a_source_without_a_picture() {
    let b = Bench::new();
    let mark = b.dir.path().join("mark");
    b.put("dark");
    b.run(|| {
        until(|| b.log() == "start marked\n");
        std::thread::sleep(CRASHES_WITHIN / 6);
        assert!(mark.exists(), "no picture, and it ran for a moment only");
        until(|| !mark.exists());
        // it ran for a while: no mark for the next one
        b.reconnect(|| {});
        until(|| b.log() == "start marked\nstart\n");
        b.remove("dark");
        b.shows();
        assert_eq!(b.feed.library.now(), (Some(Library::Nstack), None));
    });
}

/// Off just before a search: that says nothing about the library.
#[test]
fn a_search_that_is_stopped_refuses_no_library() {
    let b = Bench::new();
    b.running.store(false, Ordering::Relaxed);
    let (mut resolution, mut strih) = (None, None);
    let connected = connect_preview_receiver(
        &b.feed,
        RecvColor::default(),
        &b.running,
        None,
        &mut resolution,
        &mut strih,
    );
    assert!(connected.is_err());
    assert_eq!(b.feed.library.now(), (Some(Library::Nstack), None));
}

/// Review of v1.9.45: the camera went on with a library that had received before, for ever and
/// without a word in the status.
#[test]
fn a_library_that_can_no_longer_receive_is_said_and_comes_back() {
    for (taken, why) in [(OURS, "nstack was not found"), ("no-receiver", "receiver")] {
        let b = Bench::new();
        b.run(|| {
            b.shows();
            b.reconnect(|| match taken {
                "no-receiver" => b.put(taken),
                file => b.remove(file),
            });
            let said = b.refused();
            assert!(said.contains(why), "{said}");
            match taken {
                "no-receiver" => b.remove(taken),
                _ => stand_in(b.dir.path()),
            }
            b.shows();
            assert_eq!(b.feed.library.now(), (Some(Library::Nstack), None));
        });
    }
}

/// A source that is not there says nothing about the library.
#[test]
fn a_library_that_finds_no_source_stays() {
    let mut b = Bench::new();
    b.feed.config.find_timeout_secs = 0;
    b.put("gone");
    b.run(|| {
        std::thread::sleep(Duration::from_millis(500));
        b.remove("gone");
        b.shows();
        assert_eq!(b.feed.library.now(), (Some(Library::Nstack), None));
    });
}
