//! vstack#168: a library that does not come back while the program goes on. The next start of the program
//! goes without it, and the log says so. The program is this test once more.
#![cfg(target_os = "linux")]

use av_ndi::start_mark::{End, StartMark};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const FOLDER: &str = "MARK_OF_A_HANG_FOLDER";
/// One receiver after the other is on trial, for as long as the program runs.
const BUSY: &str = "busy";

/// A trial until the file `back` is there.
fn a_program_in(folder: &Path) {
    let log = std::fs::File::create(folder.join("log")).unwrap();
    tracing_subscriber::fmt()
        .with_writer(move || log.try_clone().unwrap())
        .with_ansi(false)
        .without_time()
        .with_target(false)
        .init();
    let mark = StartMark::new(End::Monitor, folder.join("mark"));
    let mut trial = mark.put("ours", false).unwrap();
    while !folder.join("back").exists() {
        std::thread::sleep(Duration::from_millis(20));
        if folder.ends_with(BUSY) {
            // the next one begins before this one ends
            trial = mark.put("ours", false).unwrap();
        }
    }
    drop(trial);
    std::thread::sleep(Duration::from_secs(60));
}

struct Program {
    process: Child,
    folder: PathBuf,
}

impl Program {
    fn start(dir: &Path, name: &str) -> Self {
        let folder = dir.join(name);
        std::fs::create_dir(&folder).unwrap();
        let process = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_library_that_does_not_come_back_is_left_alone"])
            .env(FOLDER, &folder)
            .spawn()
            .unwrap();
        let program = Self { process, folder };
        program.waits_for("its mark", || program.marked());
        program
    }

    fn marked(&self) -> bool {
        self.folder.join("mark").exists()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.folder.join("log")).unwrap()
    }

    fn waits_for(&self, what: &str, there: impl Fn() -> bool) {
        let begun = Instant::now();
        while !there() {
            assert!(begun.elapsed() < Duration::from_secs(30), "no {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether the mark is still there after a SIGTERM.
    fn leaves_its_mark(&mut self) -> bool {
        // SAFETY: a signal to the child of this test
        assert_eq!(unsafe { libc::kill(self.process.id() as i32, 15) }, 0);
        assert!(!self.process.wait().unwrap().success());
        self.marked()
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
fn a_library_that_does_not_come_back_is_left_alone() {
    if let Some(folder) = std::env::var_os(FOLDER) {
        return a_program_in(folder.as_ref());
    }
    let dir = tempfile::tempdir().unwrap();
    let mut busy = Program::start(dir.path(), BUSY);
    let mut hangs = Program::start(dir.path(), "hangs");
    let late = Program::start(dir.path(), "late");

    let gone = " WARN NDI display: ours has not come back for 20 s; the next start of the program goes on with the NDI SDK (vstack#168)\n";
    for program in [&hangs, &late] {
        program.waits_for("line about the hang", || !program.log().is_empty());
        assert_eq!(program.log(), gone);
    }
    std::fs::write(late.folder.join("back"), "").unwrap();
    late.waits_for("end of the mark", || !late.marked());
    late.waits_for("line that it is back", || late.log().len() > gone.len());
    let back = late.log().split_off(gone.len());
    let after = back.strip_prefix(" INFO NDI display: ours came back after ");
    let after = after.and_then(|s| s.strip_suffix(" s\n")).expect(&back);
    assert!((20..50).contains(&after.parse().unwrap()), "{back}");

    assert!(hangs.leaves_its_mark());
    assert_eq!(hangs.log(), gone, "once");
    assert!(!busy.leaves_its_mark(), "none of them hung");
    assert_eq!(busy.log(), "");
}
