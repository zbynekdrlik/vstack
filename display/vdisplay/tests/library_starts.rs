//! vstack#154: a library that ends vdisplay, hangs or gives nothing at its start costs the screens one
//! start, not every one (mediabox-besiedka-snv, 24.12.2026: nstack was built for a newer processor, and
//! vdisplay ended with SIGILL at each start until its config was changed by hand). The program itself,
//! over stand-ins for both libraries.

use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant};

const SOURCE: &str = "TEST (program)";
const ENDED: &str = "nstack cannot be used: its last start ended the program; \
                     to try it again, set the library to sdk and back";

/// A library in place of NDI's with one source, [`SOURCE`], that sends pictures. Files beside it make it
/// `crash`, `hang` or be `slow` at its start, and give `no-receiver`. `<file>.log` gets a line for each
/// receiver.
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
        int NDIlib_initialize(void) {{
            if (OURS && HERE("crash")) __builtin_trap();
            while (OURS && HERE("hang")) pause();
            if (OURS && HERE("slow")) sleep(3);
            return 1;
        }}
        const source *NDIlib_find_get_current_sources(void *f, uint32_t *n) {{
            usleep(5000);
            *n = 1;
            return &SOURCE;
        }}
        void *NDIlib_recv_create_v3(void *settings) {{
            FILE *log = fopen("{here}/{file}.log", "a");
            fputs("receiver\n", log);
            fclose(log);
            return OURS && HERE("no-receiver") ? 0 : DATA;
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
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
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
        assert!(head.starts_with("HTTP/1.1 200"), "{answer}");
        serde_json::from_str(body).ok()
    }

    /// Waits until the one receiver has its source and `right` holds, and gives the whole status.
    fn receives(&self, right: impl Fn(&Value) -> bool) -> Value {
        let begun = Instant::now();
        loop {
            let status = self.ask("GET", "/api/status", "").unwrap_or_default();
            let receiver = &status["receivers"][0];
            if receiver["connected"] == SOURCE && right(receiver) {
                return status;
            }
            let waited = begun.elapsed();
            assert!(waited < Duration::from_secs(20), "{status:#}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn log(&self, library: &str) -> usize {
        let log = self.dir.path().join(format!("{library}.log"));
        let log = std::fs::read_to_string(log).unwrap_or_default();
        log.lines().count()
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

#[test]
fn a_library_that_ended_vdisplay_is_not_started_again() {
    for (at_the_start, signal, code) in [
        ("crash", Some(libc::SIGILL), None),
        ("hang", None, Some(82)),
    ] {
        let b = Bench::new();
        b.put(at_the_start);
        let ended = b.start().ended();
        assert_eq!((ended.signal(), ended.code()), (signal, code));

        // systemd starts it again
        let mut again = b.start();
        let status = b.receives(|_| true);
        assert_eq!(status["receivers"][0]["library_problem"], ENDED);
        assert!(has_problem(&status, ENDED), "{status:#}");
        assert_eq!((b.log("libnstack.so"), b.log("libndi.so.6")), (0, 1));
        let sources = b.ask("GET", "/api/sources", "").unwrap();
        assert_eq!(sources["ndi"][0]["name"], SOURCE);

        // another version of its file, and it is chosen anew
        b.remove(at_the_start);
        for library in ["sdk", "nstack"] {
            b.ask("PUT", "/api/config", &config(library)).unwrap();
            b.receives(|r| r["library"] == library);
        }
        let status = b.receives(|r| r["library"] == "nstack" && b.log("libnstack.so") == 1);
        assert_eq!(status["receivers"][0]["library_problem"], Value::Null);
        assert!(!has_problem(&status, "nstack"), "{status:#}");
        assert!(again.stop().success());
        // it works: the next start tries it first
        let _next = b.start();
        b.receives(|_| b.log("libnstack.so") == 2);
    }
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
    }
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

    let taken = std::net::TcpListener::bind(&b.listen).unwrap();
    assert_eq!(b.start().ended().code(), Some(1));
    assert!(!b.marked());
    drop(taken);

    b.remove("slow");
    let _next = b.start();
    b.receives(|_| b.log("libnstack.so") == 1);
}
