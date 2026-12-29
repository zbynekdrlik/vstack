//! The library through which NDI goes out. CI has neither of the two, so a stand-in for each writes down
//! what the real program gives it. The program is this test once more.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ndi_output::{Ndi, NdiLibrary, Outputs, PictureForm, Wanted};
use tempfile::TempDir;

use crate::network::{Pretend, LIMIT};

const FOLDER: &str = "NDI_OUTPUT_FOLDER";
const LIBRARY: &str = "NDI_OUTPUT_LIBRARY";

/// Both libraries in one folder. They add to the file `sent` there, each with its name first. A file beside
/// them changes nstack: with `picture` or `sound` the first one ends the process, with `stuck` a picture
/// does not come back, with `closed` it is not opened to the end, with `later` it ends the process a second
/// after that, and with `none` it makes no sender. With `away` nobody takes what goes out.
struct Rig {
    folder: TempDir,
    test: &'static str,
}

/// `None` in the program itself, when it is over.
fn rig(test: &'static str) -> Option<Rig> {
    if let Some(folder) = std::env::var_os(FOLDER) {
        program(folder.as_ref());
        return None;
    }
    let folder = tempfile::tempdir().unwrap();
    let mut code = String::from(
        r#"
        #include <arpa/inet.h>
        #include <pthread.h>
        #include <signal.h>
        #include <stdint.h>
        #include <stdio.h>
        #include <stdlib.h>
        #include <string.h>
        #include <unistd.h>
        #define IS(name) (OURS && access(HERE "/" name, F_OK) == 0)
        #define SAY(...) do { \
            FILE *to = fopen(HERE "/sent", "a"); \
            fprintf(to, OURS ? "nstack " : "closed "); \
            fprintf(to, __VA_ARGS__); \
            fclose(to); \
        } while (0)
        typedef struct { const char *name; } settings;
        typedef struct {
            int width, height; uint32_t fourcc; int rate_n, rate_d; float aspect; int format;
            int64_t timecode; uint8_t *data; int stride;
        } picture;
        typedef struct { int rate, channels, samples; int64_t timecode; } sound;
        typedef struct { char *name; int ear; } sender;
        void *NDIlib_send_create(settings *s) {
            if (IS("none")) return 0;
            struct sockaddr_in at = { AF_INET, 0, { htonl(INADDR_LOOPBACK) } };
            sender *made = malloc(sizeof *made);
            *made = (sender){ strdup(s->name), socket(AF_INET, SOCK_STREAM, 0) };
            int port = 5961;
            do at.sin_port = htons(port++);
            while (port < 6960 && bind(made->ear, (struct sockaddr *)&at, sizeof at));
            listen(made->ear, 5);
            SAY("port %s %d\n", made->name, port - 1);
            return made;
        }
        static void *end(void *nothing) {
            sleep(1);
            kill(getpid(), SIGKILL);
            return 0;
        }
        long NDIlib_find_create_v2(void *settings) {
            pthread_t thread;
            if (IS("later")) pthread_create(&thread, 0, end, 0);
            while (IS("closed")) usleep(5000);
            return 1;
        }
        int NDIlib_send_get_no_connections(void *s, uint32_t ms) { return !IS("away"); }
        void NDIlib_send_destroy(sender *s) { SAY("end %s\n", s->name); close(s->ear); }
        void NDIlib_send_send_video_v2(sender *s, picture *p) {
            if (IS("picture")) kill(getpid(), SIGKILL);
            while (IS("stuck")) usleep(5000);
            SAY("picture %s %dx%d %d %.4s %d/%d %ld\n", s->name, p->width, p->height, p->stride,
                (char *)&p->fourcc, p->rate_n, p->rate_d, (long)p->timecode);
        }
        void NDIlib_send_send_audio_v3(sender *from, sound *s) {
            if (IS("sound")) kill(getpid(), SIGKILL);
            SAY("sound %s %d %d %d %ld\n", from->name, s->rate, s->channels, s->samples, (long)s->timecode);
        }
        "#,
    );
    for name in [
        "initialize",
        "destroy",
        "send_send_video_async_v2",
        "find_destroy",
        "find_wait_for_sources",
        "find_get_current_sources",
        "recv_create_v3",
        "recv_destroy",
        "recv_capture_v3",
        "recv_free_video_v2",
        "recv_free_audio_v3",
        "recv_send_metadata",
        "recv_get_performance",
    ] {
        code += &format!("long NDIlib_{name}(void) {{ return 1; }}\n");
    }
    fs::write(folder.path().join("both.c"), code).unwrap();
    let there = Rig { folder, test };
    there.compile("libndi.so.6", 0);
    there.compile("libnstack.so", 1);
    Some(there)
}

impl Rig {
    fn compile(&self, file: &str, ours: u8) {
        let made = Command::new("cc")
            // Once loaded it stays until the end of the process, as nstack does.
            .args(["-w", "-shared", "-fPIC", "-Wl,-z,nodelete"])
            .arg(format!("-DOURS={ours}"))
            .arg(format!("-DHERE=\"{}\"", self.folder.path().display()))
            .arg("-o")
            .args([self.file(file), self.file("both.c")])
            .status();
        assert!(made.expect("cc, which cargo needs too").success());
    }

    fn file(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    fn put(&self, name: &str) {
        fs::write(self.file(name), "").unwrap();
    }

    fn take(&self, name: &str) {
        fs::remove_file(self.file(name)).unwrap();
    }

    /// The file of the outputs that are on is their ids.
    fn turn_on(&self, outputs: &[&str]) {
        // The program reads it all the time.
        fs::write(self.file("next"), outputs.join(" ")).unwrap();
        fs::rename(self.file("next"), self.file("on")).unwrap();
    }

    /// `library` is `sdk`, `nstack` or `only nstack`.
    fn start(&self, library: &str) -> Program<'_> {
        self.start_with(library, &["program"])
    }

    fn start_with(&self, library: &str, outputs: &[&str]) -> Program<'_> {
        self.turn_on(outputs);
        for old in ["sent", "stop"] {
            let _ = fs::remove_file(self.file(old));
        }
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", self.test, "--nocapture"])
            .env(FOLDER, self.folder.path())
            .env(LIBRARY, library)
            .env("NSTACK_DIR", self.folder.path())
            .env("NDI_RUNTIME_DIR_V6", self.folder.path())
            .stdout(File::create(self.file("log")).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Program { child, on: self }
    }

    fn is_marked(&self) -> bool {
        mark(self.folder.path()).exists()
    }

    fn sent(&self) -> String {
        fs::read_to_string(self.file("sent")).unwrap_or_default()
    }

    /// An output looks every two seconds whether the trial is over.
    fn until_it_is_trusted(&self) {
        until("the mark goes", || !self.is_marked());
    }
}

/// As on a new box, nothing is there yet where the program keeps things.
fn mark(folder: &Path) -> PathBuf {
    folder.join("state/ndi-library")
}

/// A program that has outputs. It goes on until there is a file `stop`.
fn program(folder: &Path) {
    tracing_subscriber::fmt().with_ansi(false).init();
    let mark = mark(folder);
    let ndi = match std::env::var(LIBRARY).unwrap().as_str() {
        "only nstack" => Ndi::only_nstack(mark),
        "nstack" => Ndi::open(NdiLibrary::Nstack, mark),
        _ => Ndi::open(NdiLibrary::Sdk, mark),
    };
    let source = Pretend::default();
    source.set(|sky| sky.form = PictureForm::Nv12);
    let rate = 30.try_into().unwrap();
    let order = ["program", "crew"];
    let mut outputs = Outputs::new(Arc::new(source), Arc::new(ndi), rate, &order);
    let mut told = BTreeMap::new();
    while !folder.join("stop").exists() {
        let on = fs::read_to_string(folder.join("on")).unwrap();
        let wanted = on.split_whitespace().map(|id| {
            let wanted = Wanted {
                name: format!("the {id}"),
                show: id.into(),
                on: true,
                may_be_dark: false,
            };
            (id.to_owned(), wanted)
        });
        outputs.follow(&wanted.collect());
        let now = outputs.report();
        if now != told {
            println!("{now:?}");
            told = now;
        }
        sleep(Duration::from_millis(10));
    }
    outputs.end(Instant::now() + Duration::from_secs(5));
}

struct Program<'a> {
    child: Child,
    on: &'a Rig,
}

impl Program<'_> {
    fn log(&self) -> String {
        fs::read_to_string(self.on.file("log")).unwrap()
    }

    fn says(&self, what: &str) {
        let end = Instant::now() + LIMIT;
        while !self.log().contains(what) {
            assert!(Instant::now() < end, "no {what}: {}", self.log());
            sleep(Duration::from_millis(10));
        }
    }

    /// Waits until this library got something of a kind, and gives the words after the name of the output.
    fn sends(&self, library: &str, what: &str) -> Vec<String> {
        let line = format!("{library} {what} the program ");
        let end = Instant::now() + LIMIT;
        loop {
            let sent = self.on.sent();
            let mut whole = sent.split_inclusive('\n').filter(|it| it.ends_with('\n'));
            if let Some(words) = whole.find_map(|it| it.strip_prefix(&line)) {
                return words.split_whitespace().map(str::to_owned).collect();
            }
            assert!(Instant::now() < end, "no {line}: {}", self.log());
            sleep(Duration::from_millis(10));
        }
    }

    fn stopped(mut self) -> ExitStatus {
        self.on.put("stop");
        self.ended()
    }

    fn ended(&mut self) -> ExitStatus {
        let end = Instant::now() + LIMIT;
        loop {
            if let Some(ended) = self.child.try_wait().unwrap() {
                return ended;
            }
            assert!(Instant::now() < end, "it does not end: {}", self.log());
            sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Program<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn until(what: &str, is_so: impl Fn() -> bool) {
    let end = Instant::now() + LIMIT;
    while !is_so() {
        assert!(Instant::now() < end, "{what}");
        sleep(Duration::from_millis(10));
    }
}

/// The seconds since a time as NDI counts it.
fn ago(stamp: &str) -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    (now.as_nanos() as i64 / 100 - stamp.parse::<i64>().unwrap()) as f64 / 1e7
}

fn is_now(stamp: &str) -> bool {
    (-1.0..60.0).contains(&ago(stamp))
}

#[test]
fn pictures_and_sound_go_out_through_the_library_that_was_chosen() {
    let test = "library::pictures_and_sound_go_out_through_the_library_that_was_chosen";
    let Some(there) = rig(test) else { return };
    for (wanted, library, other) in [
        ("nstack", "nstack", "closed"),
        ("only nstack", "nstack", "closed"),
        ("sdk", "closed", "nstack"),
    ] {
        let program = there.start(wanted);
        let picture = program.sends(library, "picture");
        assert_eq!(picture[..4], ["4x2", "4", "NV12", "30/1"]);
        assert!(is_now(&picture[4]), "{picture:?}");
        let sound = program.sends(library, "sound");
        assert_eq!(sound[..3], ["48000", "2", "1600"]);
        assert!(is_now(&sound[3]), "{sound:?}");
        assert_eq!(there.is_marked(), library == "nstack", "it is on trial");
        let port = &program.sends(library, "port")[0];
        program.says(&format!("the program is on port {port}"));

        assert!(program.stopped().success());
        assert!(!there.is_marked(), "an end is not its fault");
        let sent = there.sent();
        let end = format!("{library} end the program\n");
        assert!(sent.ends_with(&end), "{sent}");
        assert!(!sent.contains(other), "{wanted}");
    }
}

#[test]
fn a_library_that_ends_the_program_is_left_alone_until_the_other_was_chosen() {
    let test = "library::a_library_that_ends_the_program_is_left_alone_until_the_other_was_chosen";
    let Some(there) = rig(test) else { return };
    there.put("picture");
    assert!(!there.start("nstack").ended().success());
    assert!(there.is_marked());

    let next = there.start("nstack");
    next.sends("closed", "picture");
    let said = next.log();
    let why = "nstack cannot be used: its last start ended the program";
    assert_eq!(said.matches(why).count(), 1, "{said}");
    assert!(next.stopped().success());
    assert!(there.is_marked(), "nobody chose anything else");

    let closed = there.start("sdk");
    closed.sends("closed", "picture");
    assert!(!there.is_marked());
}

/// Such a program has nobody who could choose, and nothing goes out without the library.
#[test]
fn where_nothing_takes_its_place_a_library_that_ended_the_program_is_told_with_the_output() {
    let test = "library::where_nothing_takes_its_place_a_library_that_ended_the_program_is_told_with_the_output";
    let Some(there) = rig(test) else { return };
    there.put("picture");
    assert!(!there.start("only nstack").ended().success());
    there.take("picture");
    let next = there.start("only nstack");
    next.says("Lost(\"nstack cannot be used: its last start ended the program");
    next.says("it is tried again 60 s after the start");
    assert!(next.stopped().success());
    assert_eq!(there.sent(), "");
}

#[test]
fn where_nothing_takes_its_place_a_missing_library_is_told_and_tried_again() {
    let test = "library::where_nothing_takes_its_place_a_missing_library_is_told_and_tried_again";
    let Some(there) = rig(test) else { return };
    there.take("libnstack.so");
    let program = there.start("only nstack");
    program.says("Lost(\"nstack cannot be used: nstack was not found");
    assert!(!there.is_marked());
    // Not into its place: the program could open half of it.
    there.compile("made", 1);
    fs::rename(there.file("made"), there.file("libnstack.so")).unwrap();
    program.sends("nstack", "picture");
    assert!(there.is_marked(), "it is on trial");
    program.says("nstack works again");
    program.says("Told { receivers: 1, how: Well }");
    there.until_it_is_trusted();

    // It gives none any more, but there is no other.
    there.put("none");
    there.turn_on(&["program", "crew"]);
    program.says("the crew does not go out over NDI: Failed to create NDI sender");
    there.take("none");
    program.says("the crew is in the network over NDI");
    assert!(program.stopped().success());
    assert!(!there.sent().contains("closed"));
}

/// Nobody may take what goes out for hours.
#[test]
fn a_library_that_ends_the_program_at_its_first_receiver_is_found_out_too() {
    let test = "library::a_library_that_ends_the_program_at_its_first_receiver_is_found_out_too";
    let Some(there) = rig(test) else { return };
    for (output, breaks) in [("program", "sound"), ("crew", "picture")] {
        there.put("away");
        let mut program = there.start_with("nstack", &[output]);
        program.says("is in the network over NDI");
        there.until_it_is_trusted();
        there.put(breaks);
        there.take("away");
        assert!(!program.ended().success());
        assert!(there.is_marked(), "{breaks}");
        fs::remove_file(mark(there.folder.path())).unwrap();
        there.take(breaks);
    }
}

#[test]
fn a_library_that_works_is_not_blamed_for_what_comes_later() {
    let test = "library::a_library_that_works_is_not_blamed_for_what_comes_later";
    let Some(there) = rig(test) else { return };
    there.put("away");
    let mut program = there.start("nstack");
    program.says("is in the network over NDI");
    there.until_it_is_trusted();
    // Its first picture is a trial of its own.
    there.take("away");
    let picture = program.sends("nstack", "picture");
    there.until_it_is_trusted();
    assert!(ago(&picture[4]) >= 3.0, "it was on trial for too short");
    program.child.kill().unwrap();
    program.ended();
    assert!(!there.is_marked());
}

#[test]
fn the_closed_library_takes_the_place_of_one_that_is_of_no_use() {
    let test = "library::the_closed_library_takes_the_place_of_one_that_is_of_no_use";
    let Some(there) = rig(test) else { return };
    there.put("none");
    let program = there.start("nstack");
    program.sends("closed", "picture");
    let said = program.log();
    assert!(said.contains("NDI goes out through nstack"), "{said}");
    let why = "nstack makes no output, and the closed library takes its place: Failed to create";
    assert!(said.contains(why), "{said}");
    there.until_it_is_trusted();
    assert!(program.stopped().success());

    there.take("libnstack.so");
    let program = there.start("nstack");
    program.sends("closed", "picture");
    let said = program.log();
    assert!(said.contains("NDI goes out through the NDI SDK"), "{said}");
    assert!(said.contains("nstack was not found"), "{said}");
    assert!(program.stopped().success());
    assert!(!there.is_marked());
}

/// Each library gives out the ports by itself, so two of them at once would mix those up.
#[test]
fn one_output_that_fails_does_not_bring_the_other_library() {
    let test = "library::one_output_that_fails_does_not_bring_the_other_library";
    let Some(there) = rig(test) else { return };
    let program = there.start("nstack");
    program.sends("nstack", "picture");
    there.put("none");
    there.turn_on(&["program", "crew"]);
    program.says("the crew does not go out over NDI: Failed to create NDI sender");
    there.take("none");
    program.says("the crew is in the network over NDI");
    let sent = there.sent();
    assert!(!sent.contains("closed"), "{sent}");
}

/// It has threads of its own from the start, and nobody has to want an output.
#[test]
fn a_library_that_ends_the_program_without_any_output_is_found_out_too() {
    let test = "library::a_library_that_ends_the_program_without_any_output_is_found_out_too";
    let Some(there) = rig(test) else { return };
    there.put("later");
    let mut program = there.start_with("nstack", &[]);
    assert!(!program.ended().success());
    assert!(there.is_marked());
}

/// Whatever else the program does goes on. The next start leaves the library alone.
#[test]
fn a_library_that_does_not_come_back_stays_on_trial() {
    let test = "library::a_library_that_does_not_come_back_stays_on_trial";
    let Some(there) = rig(test) else { return };
    there.put("stuck");
    let mut program = there.start("nstack");
    // The sound goes past it.
    program.sends("nstack", "sound");
    program.says("the program stands still");
    program.says("how: Still");
    assert!(there.is_marked(), "every other trial is over by then");
    assert!(program.child.try_wait().unwrap().is_none(), "it goes on");
}

/// What it waits for may never come.
#[test]
fn a_stop_while_the_library_is_opened_is_not_its_fault() {
    let test = "library::a_stop_while_the_library_is_opened_is_not_its_fault";
    let Some(there) = rig(test) else { return };
    there.put("closed");
    let mut program = there.start("nstack");
    until("it is opened", || there.is_marked());
    let id = program.child.id().to_string();
    assert!(Command::new("kill").arg(id).status().unwrap().success());
    program.ended();
    assert!(!there.is_marked());
}
