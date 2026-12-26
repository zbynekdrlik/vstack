//! vstack#154: a library that ends vdisplay, hangs or gives nothing at its start leaves the program and its
//! API there to say so (mediabox-besiedka-snv, 24.12.2026: nstack was built for a newer processor, and
//! vdisplay ended with SIGILL at each start). The program itself, over a stand-in for nstack, and one for
//! the NDI SDK, which it never touches.

use serde_json::Value;
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

const SOURCE: &str = "TEST (program)";
const ENDED: &str =
    "nstack cannot be used: its last start ended the program or did not come back; \
                     it is tried again 60 s after the start";

/// A library in place of NDI's with one source, [`SOURCE`], that sends pictures. Files beside it are for
/// nstack only: `<what> <where>` makes it `crash` or `hang` at its `start`, in the `search`, when it makes
/// the `receiver`, or once the first `picture` was given; it is `slow` at its start, and gives
/// `no-finder`, `no-receiver`, or `no-preview` receiver of the small picture. With `gone` it has no
/// source. `<file>.log` gets a line for each receiver, `<file>.starts` one for each start.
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
        static source SOURCE = {{ "{SOURCE}", 0 }};
        static uint8_t DATA[64 * 36 * 4];
        static const int OURS = {ours};
        #define TRIAL(where) do {{ \
            if (OURS && HERE("crash " where)) __builtin_trap(); \
            while (OURS && HERE("hang " where)) pause(); \
        }} while (0)
        typedef struct {{ source from; int color, bandwidth; }} asked;
        static void note(const char *file, const char *what) {{
            FILE *log = fopen(file, "a");
            fprintf(log, "%s\n", what);
            fclose(log);
        }}
        int NDIlib_initialize(void) {{
            note("{here}/{file}.starts", "start");
            TRIAL("start");
            if (OURS && HERE("slow")) sleep(3);
            return 1;
        }}
        void *NDIlib_find_create_v2(void *settings) {{
            return OURS && HERE("no-finder") ? 0 : DATA;
        }}
        int NDIlib_find_wait_for_sources(void *f, uint32_t ms) {{
            TRIAL("search");
            return 1;
        }}
        void NDIlib_recv_free_video_v2(void *r, void *p) {{ TRIAL("picture"); }}
        const source *NDIlib_find_get_current_sources(void *f, uint32_t *n) {{
            usleep(5000);
            *n = !HERE("gone");
            return &SOURCE;
        }}
        void *NDIlib_recv_create_v3(asked *settings) {{
            int preview = settings->bandwidth == 0;
            TRIAL("receiver");
            note("{here}/{file}.log", preview ? "preview" : "full");
            if (OURS && (HERE("no-receiver") || preview && HERE("no-preview"))) return 0;
            return DATA;
        }}
        int NDIlib_recv_capture_v3(void *r, picture *p, void *a, void *m, uint32_t ms) {{
            usleep(20000);
            memset(p, 0, sizeof *p);
            p->width = 64; p->height = 36; p->stride = 64 * 4; p->data = DATA;
            memcpy(&p->fourcc, "BGRX", 4);
            p->rate_n = 30; p->rate_d = 1; p->format = 1;
            return 1;
        }}
        "#,
        here = folder.display(),
        ours = i32::from(file == "libnstack.so"),
    );
    for name in [
        "destroy",
        "send_create",
        "send_destroy",
        "send_send_video_v2",
        "send_send_video_async_v2",
        "send_send_audio_v3",
        "send_get_no_connections",
        "find_destroy",
        "recv_destroy",
        "recv_free_audio_v3",
        "recv_send_metadata",
        "recv_get_performance",
    ] {
        code += &format!("long NDIlib_{name}(void) {{ return 1; }}\n");
    }
    let source = folder.join(file).with_extension("c");
    std::fs::write(&source, code).unwrap();
    let made = Command::new("cc")
        .args(["-w", "-shared", "-fPIC", "-o"])
        .args([&folder.join(file), &source])
        .status();
    assert!(made.expect("cc, which cargo needs too").success());
}

/// The folder of a box: both libraries, the config, the state.
struct Bench {
    dir: tempfile::TempDir,
    listen: String,
}

impl Bench {
    /// One screen shows [`SOURCE`]. The config still names the SDK (camera-box's installer wrote it so).
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        stand_in(dir.path(), "libndi.so.6");
        stand_in(dir.path(), "libnstack.so");
        // an address of its own, so no other box takes the port before vdisplay does
        static BOXES: AtomicU8 = AtomicU8::new(1);
        let [.., a, b] = std::process::id().to_be_bytes();
        let own = Ipv4Addr::new(127, a, b, BOXES.fetch_add(1, Ordering::Relaxed));
        let free = std::net::TcpListener::bind((own, 0)).unwrap();
        let b = Self {
            listen: free.local_addr().unwrap().to_string(),
            dir,
        };
        std::fs::write(b.dir.path().join("config.json"), config().to_string()).unwrap();
        b
    }

    fn put(&self, file: &str) {
        std::fs::write(self.dir.path().join(file), "").unwrap();
    }

    fn remove(&self, file: &str) {
        std::fs::remove_file(self.dir.path().join(file)).unwrap();
    }

    fn marked(&self) -> bool {
        self.dir.path().join("ndi-library-starts").exists()
    }

    fn start(&self) -> Running {
        let file = |name| self.dir.path().join(name);
        let mut said = std::fs::File::options();
        let said = said.create(true).append(true).open(file("said"));
        let child = Command::new(env!("CARGO_BIN_EXE_vdisplay"))
            .args(["--listen", &self.listen])
            .arg("--config")
            .arg(file("config.json"))
            .arg("--state")
            .arg(file("state.json"))
            .arg("--usage")
            .arg(file("usage.json"))
            .arg("--machine")
            .arg(file("machine.json"))
            .env("NSTACK_DIR", self.dir.path())
            .env("NDI_RUNTIME_DIR_V6", self.dir.path())
            .env("NO_COLOR", "1")
            .stdout(said.unwrap())
            .spawn()
            .unwrap();
        Running(child)
    }

    /// The answer's body, `None` while nobody listens.
    fn ask(&self, method: &str, path: &str, body: &str) -> Option<Value> {
        let mut s = std::net::TcpStream::connect(&self.listen).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .ok()?;
        let mut answer = String::new();
        s.read_to_string(&mut answer).ok()?;
        let (head, body) = answer.split_once("\r\n\r\n")?;
        assert!(head.starts_with("HTTP/1.1 20"), "{answer}");
        serde_json::from_str(body).ok()
    }

    /// Waits until the one receiver has its source and `right` holds, and gives the whole status.
    fn receives(&self, right: impl Fn(&Value) -> bool) -> Value {
        self.status(|r| r["connected"] == SOURCE && right(r))
    }

    /// Waits until `right` holds for the one receiver, and gives the whole status.
    fn status(&self, right: impl Fn(&Value) -> bool) -> Value {
        let begun = Instant::now();
        loop {
            let status = self.ask("GET", "/api/status", "").unwrap_or_default();
            if right(&status["receivers"][0]) {
                return status;
            }
            let waited = begun.elapsed();
            assert!(waited < Duration::from_secs(20), "{status:#}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// How often a receiver was asked for.
    fn log(&self) -> usize {
        self.lines("libnstack.so.log", "")
    }

    /// Switches the service, `None` while it is still busy with the change before.
    fn power(&self, on: bool) -> Option<Value> {
        let state = if on { "on" } else { "off" };
        self.ask("PUT", "/api/state", &format!(r#"{{"state":"{state}"}}"#))
    }

    /// The list of sources.
    fn sources(&self) -> Value {
        self.ask("GET", "/api/sources", "").unwrap()
    }

    /// How many lines of `file` have `what`.
    fn lines(&self, file: &str, what: &str) -> usize {
        let text = std::fs::read_to_string(self.dir.path().join(file)).unwrap_or_default();
        text.lines().filter(|l| l.contains(what)).count()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let said = std::fs::read_to_string(self.dir.path().join("said"));
            println!("{}", said.unwrap_or_default());
        } else {
            assert_eq!(self.lines("libndi.so.6.starts", ""), 0, "the SDK");
        }
    }
}

fn until(what: impl Fn() -> bool) {
    let begun = Instant::now();
    while !what() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// One screen on a card that is not there, silent.
fn config() -> Value {
    serde_json::json!({
        "version": 2,
        "screens": { "HDMI-A-1": {
            "video": { "ndi_source": SOURCE, "library": "sdk" },
            "audio": { "source": "off" },
            "output": { "card": "/dev/dri/card99" }
        }}
    })
}

struct Running(Child);

impl Running {
    /// How it ended by itself.
    fn ended(&mut self) -> ExitStatus {
        let begun = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(begun.elapsed() < Duration::from_secs(20), "it still runs");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// As systemd stops it.
    fn stop(&mut self) -> ExitStatus {
        // SAFETY: a signal to the child of this test
        assert_eq!(unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) }, 0);
        self.ended()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn has_problem(status: &Value, what: &str) -> bool {
    let problems = status["problems"].as_array().unwrap();
    problems.iter().any(|p| p.as_str().unwrap().contains(what))
}

/// Review of PR #165: only the opening of a library and its first receiver up to the first picture were
/// under the guard, and a hang of the receiver was not.
#[test]
fn a_library_that_ended_vdisplay_is_not_started_again() {
    std::thread::scope(|s| {
        for place in ["start", "search", "receiver", "picture"] {
            for (what, signal, code) in [
                ("crash", Some(libc::SIGILL), None),
                ("hang", None, Some(82)),
            ] {
                let named = std::thread::Builder::new().name(format!("{what} {place}"));
                let test = move || ends_once(&format!("{what} {place}"), (signal, code));
                named.spawn_scoped(s, test).unwrap();
            }
        }
    });
}

/// nstack ends the first vdisplay with `trial`, and the next one leaves it alone and says so.
fn ends_once(trial: &str, end: (Option<i32>, Option<i32>)) {
    let b = Bench::new();
    b.put(trial);
    let ended = b.start().ended();
    assert_eq!((ended.signal(), ended.code()), end);
    let (receivers, starts) = (b.log(), b.lines("libnstack.so.starts", ""));

    // systemd starts it again
    let mut again = b.start();
    let status = b.status(|r| r["library_problem"] == ENDED);
    assert_eq!(status["receivers"][0]["connected"], Value::Null);
    assert!(has_problem(&status, ENDED), "{status:#}");
    let sources = b.sources();
    assert_eq!(sources["ndi"], serde_json::json!([]));
    assert!(sources["errors"].to_string().contains(ENDED), "{sources:#}");
    let asked = (b.log(), b.lines("libnstack.so.starts", ""));
    assert_eq!(asked, (receivers, starts));

    // another version of its file, and the service off and on: it need not wait for its minute
    b.remove(trial);
    b.power(false).unwrap();
    b.power(true).unwrap();
    let status = b.receives(|r| r["library_problem"].is_null());
    assert!(!has_problem(&status, "nstack"), "{status:#}");
    assert_eq!(b.sources()["ndi"][0]["name"], SOURCE);
    until(|| !b.marked());
    assert!(again.stop().success());
    // it works: the next start has no reason to leave it alone
    let _next = b.start();
    b.receives(|r| r["library_problem"].is_null() && b.log() == receivers + 2);
}

/// Without its file, or while it gives nothing, the screens are dark and the status says why. It is tried
/// until it works, and the log has the reason once.
#[test]
fn a_library_that_gives_nothing_is_tried_until_it_works() {
    let file = "libnstack.so";
    for (what, why) in [
        (file, "nstack cannot be used: nstack was not found"),
        ("no-finder", "nstack cannot be used: "),
        ("no-receiver", "nstack cannot be used: "),
    ] {
        let b = Bench::new();
        match what {
            "libnstack.so" => b.remove(what),
            _ => b.put(what),
        }
        let _running = b.start();
        let said = |r: &Value| {
            let problem = r["library_problem"].as_str();
            problem.is_some_and(|p| p.starts_with(why) && !p.contains("SDK"))
        };
        let status = b.status(said);
        assert!(has_problem(&status, why), "{status:#}");
        if what != "no-receiver" {
            let sources = b.sources();
            assert_eq!(sources["ndi"], serde_json::json!([]));
            assert!(sources["errors"].to_string().contains(why), "{sources:#}");
        }
        std::thread::sleep(Duration::from_secs(5));
        let told = |what: &str| b.lines("said", what);
        let ends = if what == "no-receiver" { 1 } else { 2 };
        assert_eq!(told("nstack cannot be used"), ends, "{what}: once each end");
        match what {
            "libnstack.so" => stand_in(b.dir.path(), what),
            _ => b.remove(what),
        }
        let status = b.receives(|r| r["library_problem"].is_null());
        assert!(!has_problem(&status, "nstack"), "{status:#}");
        until(|| b.sources()["ndi"][0]["name"] == SOURCE);
        until(|| told("nstack works again") == ends);
    }
}

/// Third review of PR #165: a box whose library opens and gives nothing told so at each try, for ever.
#[test]
fn the_journal_has_a_problem_once() {
    let b = Bench::new();
    b.put("no-receiver");
    let _running = b.start();
    let tries = |n: usize| until(|| b.log() >= n);
    let warnings = || b.lines("said", " WARN ");
    tries(2);
    let first = warnings();
    assert!(first > 0);
    // a search that goes well is no receiver: the next one comes through its trial of 3 s
    b.put("gone");
    std::thread::sleep(Duration::from_secs(5));
    b.remove("gone");
    tries(b.log() + 2);
    assert_eq!(b.lines("said", "nstack works again"), 0);
    assert_eq!(warnings(), first);
    let line = "Failed to create NDI receiver";
    assert_eq!(b.lines("said", line), 1);
}

/// Second review of PR #165: nstack that gave no receiver for one screen was taken from the other too.
#[test]
fn a_receiver_that_works_stays_when_another_one_fails() {
    let b = Bench::new();
    b.put("no-preview");
    let mut two = config();
    let mut second = two["screens"]["HDMI-A-1"].clone();
    second["video"]["bandwidth"] = "preview".into();
    two["screens"]["HDMI-A-2"] = second;
    std::fs::write(b.dir.path().join("config.json"), two.to_string()).unwrap();
    let _running = b.start();
    until(|| b.lines("libnstack.so.log", "preview") > 2);
    let status = b.receives(|r| r["bandwidth"] == "full");
    assert_eq!(status["receivers"][0]["library_problem"], Value::Null);
    let second = &status["receivers"][1]["library_problem"];
    assert!(second.as_str().unwrap().contains("receiver"), "{status:#}");
    assert_eq!(b.lines("libnstack.so.log", "full"), 1, "connected once");
}

/// Second review of PR #165: the end of a failing start came after the off, and was remembered.
#[test]
fn an_off_while_a_library_fails_forgets_it() {
    let b = Bench::new();
    b.put("slow");
    b.put("no-finder");
    let _running = b.start();
    until(|| b.marked());
    until(|| b.power(false).is_some());
    std::thread::sleep(Duration::from_secs(4));
    assert!(!b.marked());
    b.remove("no-finder");
    b.remove("slow");
    b.power(true).unwrap();
    b.receives(|r| r["library_problem"].is_null());
    assert_eq!(b.log(), 1);
}

/// Off sends nothing to the rig (#75): a list of the sources starts no library either.
#[test]
fn a_vdisplay_that_is_off_starts_no_library() {
    let b = Bench::new();
    b.put("crash start");
    let mut running = {
        std::fs::write(b.dir.path().join("state.json"), r#"{"state":"off"}"#).unwrap();
        b.start()
    };
    let begun = Instant::now();
    let sources = loop {
        if let Some(sources) = b.ask("GET", "/api/sources", "") {
            break sources;
        }
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        sources.to_string().contains("the service is off"),
        "{sources:#}"
    );
    assert!(running.0.try_wait().unwrap().is_none());
    assert_eq!(b.lines("libnstack.so.starts", ""), 0);
    b.remove("crash start");
    b.power(true).unwrap();
    b.receives(|r| r["library_problem"].is_null() && b.log() == 1);
}

/// A stop, or an address that is taken, in the seconds in which the library starts says nothing about
/// the library.
#[test]
fn what_ends_vdisplay_for_another_reason_is_not_the_library_s() {
    let b = Bench::new();
    b.put("slow");
    let mut stopped = b.start();
    let begun = Instant::now();
    while !b.marked() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(stopped.stop().success(), "its screens are closed first");
    assert!(!b.marked());

    // now and then vdisplay is gone before the library starts, so more than once
    let taken = std::net::TcpListener::bind(&b.listen).unwrap();
    for _ in 0..10 {
        assert_eq!(b.start().ended().code(), Some(1));
        assert!(!b.marked());
    }
    drop(taken);

    b.remove("slow");
    let _next = b.start();
    b.receives(|_| b.log() == 1);
}
