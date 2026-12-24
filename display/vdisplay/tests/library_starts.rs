//! vstack#154: a library that ends vdisplay, hangs or gives nothing at its start costs the screens one
//! start, not every one (mediabox-besiedka-snv, 24.12.2026: nstack was built for a newer processor, and
//! vdisplay ended with SIGILL at each start until its config was changed by hand). The program itself,
//! over stand-ins for both libraries.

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
                     to try it again, set the library to sdk and back";

/// A library in place of NDI's with one source, [`SOURCE`], that sends pictures. Files beside it are for
/// nstack only: `<what> <where>` makes it `crash` or `hang` at its `start`, in the `search`, when it makes
/// the `receiver`, or once the first `picture` was given; it is `slow` at its start, and gives
/// `no-finder`, `no-receiver`, or `no-preview` receiver of the small picture. With `no-sdk` the other one
/// gives no finder, and with `gone` neither has a source. `<file>.log` gets a line for each receiver, `<file>.starts` one for each start.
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
            return (OURS ? HERE("no-finder") : HERE("no-sdk")) ? 0 : DATA;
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
    /// One screen shows [`SOURCE`] with nstack.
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
        std::fs::write(b.dir.path().join("config.json"), config("nstack")).unwrap();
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

    fn log(&self, library: &str) -> usize {
        self.lines(&format!("{library}.log"), "")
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

/// One screen on a card that is not there, silent, with this library.
fn config(library: &str) -> String {
    serde_json::json!({
        "version": 2,
        "screens": { "HDMI-A-1": {
            "video": { "ndi_source": SOURCE, "library": library },
            "audio": { "source": "off" },
            "output": { "card": "/dev/dri/card99" }
        }}
    })
    .to_string()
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

/// nstack ends the first vdisplay with `trial`, and the next one leaves it alone until it is chosen anew.
fn ends_once(trial: &str, end: (Option<i32>, Option<i32>)) {
    let b = Bench::new();
    b.put(trial);
    let ended = b.start().ended();
    assert_eq!((ended.signal(), ended.code()), end);
    let before = b.log("libnstack.so");

    // systemd starts it again
    let mut again = b.start();
    let status = b.receives(|_| true);
    let why = format!("{ENDED}; the NDI SDK is used");
    assert_eq!(status["receivers"][0]["library_problem"], *why);
    assert!(has_problem(&status, ENDED), "{status:#}");
    assert_eq!((b.log("libnstack.so"), b.log("libndi.so.6")), (before, 1));
    let sources = b.ask("GET", "/api/sources", "").unwrap();
    assert_eq!(sources["ndi"][0]["name"], SOURCE);

    // another version of its file, and it is chosen anew
    b.remove(trial);
    for library in ["sdk", "nstack"] {
        b.ask("PUT", "/api/config", &config(library)).unwrap();
        b.receives(|r| r["library"] == library);
    }
    let status = b.receives(|r| r["library"] == "nstack" && b.log("libnstack.so") > before);
    assert_eq!(status["receivers"][0]["library_problem"], Value::Null);
    assert!(!has_problem(&status, "nstack"), "{status:#}");
    assert!(again.stop().success());
    // it works: the next start tries it first
    let _next = b.start();
    b.receives(|_| b.log("libnstack.so") == before + 2);
}

#[test]
fn a_box_without_the_library_shows_its_picture_with_the_other_one() {
    for (taken, why) in [
        (
            "libnstack.so",
            "nstack cannot be used: nstack was not found",
        ),
        ("no-receiver", "nstack cannot be used: "),
    ] {
        let b = Bench::new();
        match taken {
            "no-receiver" => b.put(taken),
            file => b.remove(file),
        }
        let _running = b.start();
        let status = b.receives(|_| b.log("libndi.so.6") == 1);
        assert!(has_problem(&status, why), "{status:#}");
        assert!(has_problem(&status, "; the NDI SDK is used"), "{status:#}");
    }
}

/// Review of PR #165: one failed start of nstack left a box without the SDK dark for good, and its status
/// said that the SDK was used.
#[test]
fn a_box_with_nothing_but_the_library_tries_it_until_it_works() {
    let b = Bench::new();
    b.put("no-sdk");
    b.put("no-finder");
    let _running = b.start();
    let neither = "; nor can the NDI SDK: ";
    let said = |r: &Value| {
        r["library_problem"]
            .as_str()
            .is_some_and(|p| p.contains(neither))
    };
    let status = b.status(said);
    assert!(
        has_problem(&status, "nstack cannot be used: "),
        "{status:#}"
    );
    assert!(!has_problem(&status, "SDK is used"), "{status:#}");
    until(|| b.lines("libnstack.so.starts", "") > 2);
    let said = |what: &str| b.lines("said", what);
    assert_eq!(said("nstack cannot be used"), 1, "not at each try");
    assert_eq!(said("nstack starts"), 1);
    // a list of the sources does so too
    let listed = || b.ask("GET", "/api/sources", "").unwrap()["ndi"].clone();
    assert_eq!(listed(), serde_json::json!([]));
    b.remove("no-finder");
    let status = b.receives(|r| r["library_problem"].is_null());
    assert_eq!(b.log("libnstack.so"), 1, "{status:#}");
    until(|| listed()[0]["name"] == SOURCE);
    until(|| said("nstack works again") == 2);
}

/// Third review of PR #165: a box whose libraries open and give nothing told so at each try, for ever.
#[test]
fn the_journal_has_a_problem_once() {
    let b = Bench::new();
    b.put("no-sdk");
    b.put("no-receiver");
    let _running = b.start();
    let tries = |n: usize| until(|| b.log("libnstack.so") >= n);
    let warnings = || b.lines("said", " WARN ");
    tries(2);
    let first = warnings();
    assert!(first > 0);
    // a search that goes well is no receiver: the next one comes through its trial of 3 s
    let starts = || b.lines("libnstack.so.starts", "");
    let before = starts();
    b.put("gone");
    until(|| starts() > before);
    std::thread::sleep(Duration::from_secs(5));
    b.remove("gone");
    tries(b.log("libnstack.so") + 2);
    assert_eq!(b.lines("said", "nstack works again"), 0);
    assert_eq!(warnings(), first);
    for what in ["receiver", "finder"] {
        let line = format!("Failed to create NDI {what}; retrying");
        assert_eq!(b.lines("said", &line), 1);
    }
}

/// Second review of PR #165: the status went on saying that the SDK cannot be used after it could. Third
/// review: until it had the source.
#[test]
fn the_status_forgets_that_the_sdk_failed_when_it_receives() {
    let b = Bench::new();
    std::fs::write(b.dir.path().join("ndi-library-starts"), "nstack").unwrap();
    b.put("no-sdk");
    b.put("gone");
    let _running = b.start();
    let says = |r: &Value, what: &str| r["library_problem"].as_str().unwrap().contains(what);
    b.status(|r| r.is_object() && says(r, "; nor can the NDI SDK: "));
    b.remove("no-sdk");
    b.status(|r| says(r, "; the NDI SDK is used") && !says(r, "nor can"));
    assert_eq!(b.lines("libnstack.so.starts", ""), 0);
}

/// Second review of PR #165: nstack that gave no receiver for one screen was taken from the other too, and
/// where nothing else works that went on for ever.
#[test]
fn a_receiver_that_works_stays_when_another_one_fails() {
    for with_the_sdk in [true, false] {
        let b = Bench::new();
        b.put("no-preview");
        if !with_the_sdk {
            b.put("no-sdk");
        }
        let mut two: Value = serde_json::from_str(&config("nstack")).unwrap();
        let mut second = two["screens"]["HDMI-A-1"].clone();
        second["video"]["bandwidth"] = "preview".into();
        two["screens"]["HDMI-A-2"] = second;
        std::fs::write(b.dir.path().join("config.json"), two.to_string()).unwrap();
        let _running = b.start();
        until(|| match with_the_sdk {
            true => b.lines("libndi.so.6.log", "preview") == 1,
            false => b.lines("libnstack.so.log", "preview") > 2,
        });
        let status = b.receives(|r| r["bandwidth"] == "full");
        assert_eq!(status["receivers"][0]["library_problem"], Value::Null);
        let second = &status["receivers"][1]["library_problem"];
        assert!(second.as_str().unwrap().contains("receiver"), "{status:#}");
        assert_eq!(b.lines("libnstack.so.log", "full"), 1, "connected once");
        assert_eq!(b.lines("libndi.so.6.log", "full"), 0);
    }
}

/// Second review of PR #165: the end of a failing start came after the off, and was remembered.
#[test]
fn an_off_while_a_library_fails_forgets_it() {
    let b = Bench::new();
    b.put("slow");
    b.put("no-finder");
    let _running = b.start();
    until(|| b.marked());
    let power = |on: &str| b.ask("PUT", "/api/state", &format!(r#"{{"state":"{on}"}}"#));
    until(|| power("off").is_some());
    assert!(b.marked(), "it still starts");
    until(|| !b.marked());
    b.remove("no-finder");
    b.remove("slow");
    power("on").unwrap();
    b.receives(|r| r["library_problem"].is_null());
    assert_eq!((b.log("libnstack.so"), b.log("libndi.so.6")), (1, 0));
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
    // on again after an error, it is tried again
    b.remove("crash start");
    b.put("no-finder");
    let power = |on: &str| {
        b.ask("PUT", "/api/state", &format!(r#"{{"state":"{on}"}}"#))
            .unwrap()
    };
    power("on");
    b.receives(|_| b.log("libndi.so.6") == 1);
    b.remove("no-finder");
    power("off");
    power("on");
    b.receives(|r| r["library_problem"].is_null() && b.log("libnstack.so") == 1);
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
    b.receives(|_| b.log("libnstack.so") == 1);
}
