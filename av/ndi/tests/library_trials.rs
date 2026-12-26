//! vstack#154, review of PR #165: what a library does for the first time -- its search, its receiver, its
//! first picture -- is a trial under the mark, for a while and whatever it gives. Over a stand-in for
//! nstack. Each test has a process of its own (nextest), so it may set the variables.
#![cfg(target_os = "linux")]

use av_ndi::library::NdiLibrary::{self, Nstack, Sdk};
use av_ndi::library_choice::{NdiLibraryChoice, Receiver, CRASHES_WITHIN};
use av_ndi::ndi::{NdiFinder, RecvOptions};
use av_ndi::start_mark::{End, StartMark};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A library with the source "TEST (program)" and its pictures. Files beside it take something away: `gone`
/// the source, `dark` the pictures, `no-finder` and `no-receiver` these. `log` gets a line for each search and each receiver, with `marked`
/// while the file `mark` stands.
fn stand_in(folder: &Path, file: &str) {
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
        static source SOURCE = {{ "TEST (program)", 0 }};
        static uint8_t DATA[64 * 36 * 4];
        static int searched;
        static void note(const char *what) {{
            FILE *log = fopen("{here}/log", "a");
            fprintf(log, "%s%s\n", what, HERE("mark") ? " marked" : "");
            fclose(log);
        }}
        void *NDIlib_find_create_v2(void *settings) {{
            searched = 0;
            return HERE("no-finder") ? 0 : DATA;
        }}
        int NDIlib_find_wait_for_sources(void *f, uint32_t ms) {{
            usleep(5000);
            if (!searched++) note("search");
            return 1;
        }}
        const source *NDIlib_find_get_current_sources(void *f, uint32_t *n) {{
            *n = !HERE("gone");
            return &SOURCE;
        }}
        void *NDIlib_recv_create_v3(void *settings) {{
            note("receiver");
            return HERE("no-receiver") ? 0 : DATA;
        }}
        int NDIlib_recv_capture_v3(void *r, picture *p, void *a, void *m, uint32_t ms) {{
            usleep(5000);
            if (HERE("dark")) return 0;
            memset(p, 0, sizeof *p);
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
        "find_destroy",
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

struct Bench {
    choice: NdiLibraryChoice,
    dir: tempfile::TempDir,
}

impl Bench {
    /// `end` wants nstack.
    fn new(end: End) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (variable, file) in [
            ("NSTACK_DIR", "libnstack.so"),
            ("NDI_RUNTIME_DIR_V6", "libndi.so.6"),
        ] {
            stand_in(dir.path(), file);
            std::env::set_var(variable, dir.path());
        }
        let choice = NdiLibraryChoice::new(end, Nstack, dir.path().join("mark"));
        Self { choice, dir }
    }

    /// `end` has nstack and nothing to take its place.
    fn only_nstack(end: End) -> Self {
        let Self { dir, .. } = Self::new(end);
        let mark = Arc::new(StartMark::new(end, dir.path().join("mark")));
        let choice = NdiLibraryChoice::only_nstack(mark);
        Self { choice, dir }
    }

    fn put(&self, file: &str) {
        std::fs::write(self.dir.path().join(file), "").unwrap();
    }

    fn remove(&self, file: &str) {
        std::fs::remove_file(self.dir.path().join(file)).unwrap();
    }

    fn marked(&self) -> bool {
        self.dir.path().join("mark").exists()
    }

    /// What the library was asked for since the last look.
    fn log(&self) -> String {
        let log = self.dir.path().join("log");
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        std::fs::write(&log, "").unwrap();
        said
    }

    /// Searches while `keep` holds.
    fn connect(&self, keep: impl Fn() -> bool) -> anyhow::Result<Receiver<'_>> {
        assert_eq!(self.choice.for_search(load), Nstack);
        self.search(Nstack, 20, keep)
    }

    /// The same for so many seconds, with `library` as it is.
    fn search(
        &self,
        library: NdiLibrary,
        seconds: u32,
        keep: impl Fn() -> bool,
    ) -> anyhow::Result<Receiver<'_>> {
        let options = RecvOptions {
            library,
            ..RecvOptions::default()
        };
        self.choice
            .connect(seconds, "TEST", options, keep, |sources, _| {
                sources.first().map(|s| s.name.clone())
            })
    }

    /// Receives until the mark goes, and gives how long that took.
    fn on_trial(&self, receiver: &mut Receiver) -> Duration {
        let begun = Instant::now();
        loop {
            let picture = receiver.ndi.capture_frame(100).unwrap().is_some();
            receiver.goes_on(picture);
            let took = begun.elapsed();
            if !self.marked() {
                return took;
            }
            assert!(took < Duration::from_secs(20));
        }
    }
}

fn load(library: NdiLibrary) -> anyhow::Result<()> {
    NdiFinder::with_library(library).map(drop)
}

/// The timers that this process has.
fn limits() -> usize {
    let timers = std::fs::read_to_string("/proc/self/timers").unwrap();
    timers.lines().filter(|l| l.starts_with("ID:")).count()
}

/// A trial's time, with some for a busy computer.
fn a_trial_long(took: Duration) -> bool {
    (CRASHES_WITHIN * 4 / 5..CRASHES_WITHIN * 2).contains(&took)
}

#[test]
fn a_library_is_on_trial_until_it_gave_pictures_for_a_while() {
    let b = Bench::new(End::Screens);
    let mut receiver = b.connect(|| true).unwrap();
    assert_eq!(b.log(), "search marked\nreceiver marked\n");
    assert!(b.marked());
    let took = b.on_trial(&mut receiver);
    assert!(a_trial_long(took), "{took:?}");
    assert_eq!(limits(), 0);
    // it came through: no more trials
    drop(receiver);
    let mut again = b.connect(|| true).unwrap();
    assert_eq!(b.log(), "search\nreceiver\n");
    assert!(b.on_trial(&mut again) < CRASHES_WITHIN / 4);
    // it may be another file by now
    drop(again);
    b.choice.want(Sdk);
    b.choice.for_search(load);
    b.choice.want(Nstack);
    drop(b.connect(|| true).unwrap());
    assert_eq!(b.log(), "search marked\nreceiver marked\n");
    assert!(!b.marked());
}

/// A source that is not there, or sends nothing, does not hold the mark up: what ends the program then
/// is not the library's fault.
#[test]
fn a_trial_ends_without_a_source_and_without_pictures() {
    let b = Bench::new(End::Screens);
    b.put("gone");
    let begun = Instant::now();
    // the mark stands at the first look, and the search is stopped when it went
    assert!(b.connect(|| b.marked()).is_err());
    assert!(a_trial_long(begun.elapsed()), "{:?}", begun.elapsed());
    assert_eq!(b.choice.now(), (Some(Nstack), None), "no fault of its own");
    b.put("dark");
    b.remove("gone");
    let mut receiver = b.connect(|| true).unwrap();
    assert_eq!(b.log(), "search marked\nsearch\nreceiver marked\n");
    let took = b.on_trial(&mut receiver);
    assert!(a_trial_long(took), "{took:?}");
    drop(receiver);
    let mut receiver = b.connect(|| true).unwrap();
    assert_eq!(b.log(), "search\nreceiver\n");
    // the first picture comes late: what it sets off is on trial too
    b.remove("dark");
    assert!(receiver.ndi.capture_frame(100).unwrap().is_some());
    receiver.goes_on(true);
    assert!(b.marked());
    let took = b.on_trial(&mut receiver);
    assert!(a_trial_long(took), "{took:?}");
}

/// Only a library that gives no finder or no receiver is at fault for a search without one.
#[test]
fn a_search_that_ends_is_the_library_s_fault_only_when_it_gave_nothing() {
    let b = Bench::new(End::Screens);
    let refused = || b.choice.problem();
    assert!(b.connect(|| false).is_err());
    assert_eq!(refused(), None, "stopped");
    let set_to_the_sdk = || {
        b.choice.want(Sdk);
        true
    };
    assert!(b.connect(set_to_the_sdk).is_err());
    assert_eq!(refused(), None, "another one is wanted");
    b.choice.want(Nstack);
    b.put("gone");
    assert!(b.search(Nstack, 0, || true).is_err());
    assert_eq!(refused(), None, "no source");
    b.remove("gone");

    let receiver = b.connect(|| true).unwrap();
    assert!(!receiver.moves_on());
    b.choice.want(Sdk);
    assert!(receiver.moves_on());
    drop(receiver);

    for taken in ["no-finder", "no-receiver"] {
        b.choice.want(Nstack);
        b.choice.for_search(load);
        b.put(taken);
        assert!(b.search(Nstack, 20, || true).is_err());
        let why = refused().unwrap();
        let what = taken.strip_prefix("no-").unwrap();
        assert!(
            why.contains(what) && why.ends_with("the NDI SDK is used"),
            "{why}"
        );
        // the SDK's turn, and it gives nothing either; then it does, at first without the source
        assert!(b.search(Sdk, 20, || true).is_err());
        let neither = refused().unwrap();
        assert!(neither.contains("; nor can the NDI SDK: "), "{neither}");
        b.remove(taken);
        b.put("gone");
        assert!(b.search(Sdk, 0, || true).is_err());
        assert_eq!(refused(), Some(why));
        b.remove("gone");
        drop(b.search(Sdk, 20, || true).unwrap());
        // a list of the sources tells it too
        b.put("no-finder");
        assert!(b.choice.finder(Sdk).is_err());
        assert!(refused().unwrap().contains("; nor can the NDI SDK: "));
        b.remove("no-finder");
        assert!(b.choice.finder(Sdk).is_ok());
    }
    assert!(!b.marked());
}

/// vdisplay has nothing to show without its receiver, a camera goes on without its monitor.
#[test]
fn a_trial_has_a_limit_only_where_the_receiver_is_all_there_is() {
    for (end, limited) in [(End::Screens, 1), (End::Monitor, 0)] {
        let b = Bench::new(end);
        let searches = std::cell::Cell::new(None);
        let receiver = b.connect(|| {
            searches.set(Some(limits()));
            true
        });
        assert_eq!((searches.get(), limits()), (Some(limited), limited));
        assert!(b.marked());
        drop(receiver);
        assert_eq!(limits(), 0);
        assert!(!b.marked());
    }
}

/// The SDK's stand-in is there and works, and is asked for nothing.
#[test]
fn with_nothing_in_its_place_the_sdk_is_never_asked() {
    let b = Bench::only_nstack(End::Screens);
    let problem = || b.choice.problem().unwrap_or_default();
    for (taken, asked) in [
        ("no-finder", ""),
        ("no-receiver", "search marked\nreceiver marked\n"),
    ] {
        b.put(taken);
        for _ in 0..2 {
            assert!(b.connect(|| true).is_err());
            assert_eq!(b.log(), asked, "{taken}");
            let what = taken.strip_prefix("no-").unwrap();
            let why = problem();
            assert!(why.contains(what) && !why.contains("SDK"), "{why}");
        }
        assert!(
            b.choice.finder(Nstack).is_err(),
            "not before it is tried again"
        );
        b.remove(taken);
        drop(b.connect(|| true).unwrap());
        assert_eq!(b.log(), "search marked\nreceiver marked\n");
        assert_eq!(problem(), "");
        assert!(b.choice.finder(Nstack).is_ok());
    }
    // its file is gone: no search, and the reason is the file
    std::fs::remove_file(b.dir.path().join("libnstack.so")).unwrap();
    b.choice.stopped();
    assert_eq!(b.choice.for_search(load), Nstack);
    let e = b.search(Nstack, 20, || true).err().unwrap().to_string();
    assert!(
        e.starts_with("nstack cannot be used: nstack was not found"),
        "{e}"
    );
    assert_eq!((e, b.log()), (problem(), String::new()));
    assert!(!b.marked());
}
