//! vstack#154: the monitor's receiver over stand-ins for both libraries, by the thread of layout 3's
//! tiles, which needs no screen.

use super::*;
use crate::camera_config::Library;
use crate::ndi_library_choice::CRASHES_WITHIN;
use crate::start_mark::End;
use std::path::Path;

/// A library in place of NDI's: one source, "TEST (monitor)", whose pictures are all `grey`. A file
/// beside it takes something away: `gone` the source, `no-receiver` the receiver, `dark` the pictures. In `<file>.log` it
/// says whether the mark stood at each receiver's start, at its first picture and at its second.
fn stand_in(folder: &Path, file: &str, grey: u8) {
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
        const source *NDIlib_find_get_current_sources(void *f, uint32_t *n) {{
            usleep(5000);
            *n = !HERE("gone");
            return &SOURCE;
        }}
        void *NDIlib_recv_create_v3(void *settings) {{
            note("start");
            pictures = 0;
            return HERE("no-receiver") ? 0 : DATA;
        }}
        int NDIlib_recv_capture_v3(void *r, picture *p, void *a, void *m, uint32_t ms) {{
            usleep(5000);
            if (HERE("dark")) return 0;
            if (++pictures <= 2) note(pictures == 1 ? "first" : "second");
            memset(p, 0, sizeof *p);
            memset(DATA, {grey}, sizeof DATA);
            p->width = 64; p->height = 36; p->stride = 64 * 4; p->data = DATA;
            memcpy(&p->fourcc, "BGRX", 4);
            p->rate_n = 30; p->rate_d = 1; p->format = 1;
            return 1;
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

fn until(what: impl Fn() -> bool) {
    let begun = Instant::now();
    while !what() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    }
}

const SDK: u8 = 40;
const OURS: u8 = 200;

struct Bench {
    dir: tempfile::TempDir,
    feed: Feed,
    running: AtomicBool,
    want: AtomicBool,
    tiles: Mailbox,
}

impl Bench {
    /// Both libraries are there, and `library` is set.
    fn new(library: Library) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for name in ["NDI_RUNTIME_DIR_V6", "NSTACK_DIR"] {
            std::env::set_var(name, dir.path());
        }
        stand_in(dir.path(), "libndi.so.6", SDK);
        stand_in(dir.path(), "libnstack.so", OURS);
        let mark = dir.path().join("mark");
        Self {
            feed: Feed {
                config: NdiDisplayConfig {
                    source_name: "TEST (monitor)".to_string(),
                    find_timeout_secs: 60,
                    ..NdiDisplayConfig::default()
                },
                library: Arc::new(NdiLibraryChoice::new(End::Monitor, library, mark)),
            },
            dir,
            running: AtomicBool::new(true),
            want: AtomicBool::new(true),
            tiles: Mailbox::default(),
        }
    }

    /// Does `what` while the tiles are received.
    fn run(&self, what: impl FnOnce()) {
        let lay = preview_layout::layout(1920, 1080);
        let stride = tile_row_stride(&lay);
        std::thread::scope(|s| {
            s.spawn(|| {
                run_tile_feed(
                    &self.feed,
                    &self.running,
                    &self.want,
                    &self.tiles,
                    lay,
                    stride,
                )
            });
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(what));
            self.running.store(false, Ordering::Relaxed);
            done.unwrap();
        });
    }

    /// The receiver ends, as when layout 3 goes, `then` happens, and it comes again.
    fn reconnect(&self, then: impl FnOnce()) {
        self.want.store(false, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(300));
        then();
        self.want.store(true, Ordering::Relaxed);
    }

    /// Waits until the tiles are as bright as this.
    fn shows(&self, grey: u8) {
        let (begun, mut seen, mut row) = (Instant::now(), 0, Vec::new());
        let mut brightest = None;
        // not one from before
        self.tiles.take_newer(&mut seen, &mut row);
        while brightest != Some(grey) {
            let waited = begun.elapsed();
            assert!(
                waited < Duration::from_secs(20),
                "{brightest:?}, not {grey}"
            );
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

    fn log(&self, library: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(format!("{library}.log"))).unwrap_or_default()
    }

    /// Waits until the SDK took the place of nstack, and gives the reason.
    fn refused(&self) -> String {
        self.shows(SDK);
        match self.feed.library.now() {
            (Some(Library::Sdk), Some(why)) => why,
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn the_receiver_goes_over_to_the_library_that_is_set() {
    let b = Bench::new(Library::Sdk);
    let library = &b.feed.library;
    b.remove("libnstack.so");
    b.run(|| {
        b.shows(SDK);
        // its file is not there: the old one goes on
        library.want(Library::Nstack);
        until(|| library.now().1.is_some());
        assert!(b.refused().contains("nstack was not found"));
        stand_in(b.dir.path(), "libnstack.so", OURS);
        library.want(Library::Nstack);
        b.shows(OURS);
        assert_eq!(library.now(), (Some(Library::Nstack), None));
        library.want(Library::Sdk);
        b.shows(SDK);
    });
}

#[test]
fn a_search_ends_when_another_library_is_set() {
    let b = Bench::new(Library::Sdk);
    b.put("gone");
    b.run(|| {
        until(|| b.feed.library.now().0.is_some());
        b.feed.library.want(Library::Nstack);
        until(|| b.feed.library.now().0 == Some(Library::Nstack));
        b.remove("gone");
        b.shows(OURS);
    });
    assert_eq!(b.log("libndi.so.6"), "");
}

/// Review of v1.9.45: a library that crashes when it begins to receive did so at every start of the
/// camera, because only its loading was marked. Review of PR #165: or just after its first picture.
#[test]
fn the_mark_stands_until_a_library_gave_pictures_for_a_while() {
    let b = Bench::new(Library::Nstack);
    let mark = b.dir.path().join("mark");
    let connects = |n: usize| {
        until(|| b.log("libnstack.so").matches("second").count() >= n);
    };
    b.run(|| {
        connects(1);
        let marked = "start marked\nfirst marked\nsecond marked\n";
        assert_eq!(b.log("libnstack.so"), marked);
        until(|| !mark.exists());
        // it can receive: no mark for the next one
        b.reconnect(|| {});
        connects(2);
        let again = format!("{marked}start\nfirst\nsecond\n");
        assert_eq!(b.log("libnstack.so"), again);
        b.feed.library.want(Library::Sdk);
        b.shows(SDK);
        assert!(!b.log("libndi.so.6").contains("marked"));
        b.feed.library.want(Library::Nstack);
        connects(3);
        assert_eq!(b.log("libnstack.so"), format!("{again}{marked}"));
    });
    assert!(!mark.exists());
}

/// The strih's picture on the whole monitor comes another way than the tiles.
#[test]
fn whole_pictures_end_the_mark_too() {
    let b = Bench::new(Library::Nstack);
    let mark = b.dir.path().join("mark");
    let (mut resolution, mut strih) = (None, None);
    let connected =
        connect_preview_receiver(&b.feed, &b.running, None, &mut resolution, &mut strih);
    let mut receiver = connected.unwrap();
    assert!(mark.exists());
    assert_eq!(receiver.source_name(), "TEST (monitor)");
    let picture = receiver.frame(100).unwrap().unwrap();
    assert_eq!((picture.width, picture.height), (64, 36));
    assert!(picture.data.contains(&OURS));
    let begun = Instant::now();
    while mark.exists() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        receiver.frame(100).unwrap();
    }
    assert!(begun.elapsed() > CRASHES_WITHIN / 2);
    assert!(!receiver.moves_on());
    b.feed.library.want(Library::Sdk);
    assert!(receiver.moves_on());
}

/// Review of v1.9.45: a source that is there and sends nothing kept the mark up for ever, and whatever
/// ended vcapture then was blamed on the library.
#[test]
fn the_mark_does_not_stand_for_a_source_without_a_picture() {
    let b = Bench::new(Library::Nstack);
    let mark = b.dir.path().join("mark");
    b.put("dark");
    b.run(|| {
        until(|| b.log("libnstack.so") == "start marked\n");
        std::thread::sleep(CRASHES_WITHIN / 6);
        assert!(mark.exists(), "no picture, and it ran for a moment only");
        until(|| !mark.exists());
        // it ran for a while: no mark for the next one
        b.reconnect(|| {});
        until(|| b.log("libnstack.so") == "start marked\nstart\n");
        b.remove("dark");
        b.shows(OURS);
        assert_eq!(b.feed.library.now(), (Some(Library::Nstack), None));
    });
}

/// Off, or another library is set, just before a search: that says nothing about the library.
#[test]
fn a_search_that_is_stopped_refuses_no_library() {
    let b = Bench::new(Library::Nstack);
    b.running.store(false, Ordering::Relaxed);
    let (mut resolution, mut strih) = (None, None);
    let connected =
        connect_preview_receiver(&b.feed, &b.running, None, &mut resolution, &mut strih);
    assert!(connected.is_err());
    assert_eq!(b.feed.library.now(), (Some(Library::Nstack), None));
}

/// Review of v1.9.45: the camera went on with a library that had received before, for ever and
/// without a word in the status.
#[test]
fn a_library_that_can_no_longer_receive_leaves_the_sdk() {
    for (taken, why) in [
        ("libnstack.so", "nstack was not found"),
        ("no-receiver", "receiver"),
    ] {
        let b = Bench::new(Library::Nstack);
        b.run(|| {
            b.shows(OURS);
            b.reconnect(|| match taken {
                "no-receiver" => b.put(taken),
                file => b.remove(file),
            });
            until(|| b.feed.library.now().0 != Some(Library::Nstack));
            if taken == "no-receiver" {
                b.remove(taken);
            }
            let said = b.refused();
            assert!(said.contains(why), "{said}");
        });
    }
}

/// A source that is not there says nothing about the library.
#[test]
fn a_library_that_finds_no_source_stays() {
    let mut b = Bench::new(Library::Nstack);
    b.feed.config.find_timeout_secs = 0;
    b.put("gone");
    b.run(|| {
        std::thread::sleep(Duration::from_millis(500));
        b.remove("gone");
        b.shows(OURS);
        assert_eq!(b.feed.library.now(), (Some(Library::Nstack), None));
    });
}
