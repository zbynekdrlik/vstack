//! vstack#154: which marks stay when the process ends under them. The process is this test once more.
#![cfg(target_os = "linux")]

use av_ndi::start_mark::{End, StartMark, EXIT_CODE, START_LIMIT_S};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const FOLDER: &str = "MARK_ENDS_FOLDER";

/// One library starts and hangs, another one's receiver is on trial without a limit.
fn hang_in(folder: &Path) {
    let monitor = StartMark::new(End::Monitor, folder.join("monitor"));
    let _trial = monitor.put("ours", false).unwrap();
    let screens = StartMark::new(End::Screens, folder.join("screens"));
    let hang = || std::thread::sleep(Duration::from_secs(60));
    screens.run("ours", hang).unwrap();
}

#[test]
fn only_what_took_too_long_leaves_its_mark() {
    if let Some(folder) = std::env::var_os(FOLDER) {
        return hang_in(folder.as_ref());
    }
    let dir = tempfile::tempdir().unwrap();
    let mark = |process: &str, name: &str| dir.path().join(process).join(name).exists();
    let start = |process: &str, says_to: Stdio| -> Child {
        let folder = dir.path().join(process);
        std::fs::create_dir(&folder).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "only_what_took_too_long_leaves_its_mark"])
            .env(FOLDER, folder)
            .stderr(says_to)
            .spawn()
            .unwrap();
        let begun = Instant::now();
        while !mark(process, "screens") {
            assert!(begun.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        child
    };
    let begun = Instant::now();
    // nobody reads what the last one says, and there is no room for more
    let (_unread, full) = std::io::pipe().unwrap();
    // SAFETY: a flag of this test's own pipe
    let blocks = |flags: i32| unsafe { libc::fcntl(full.as_raw_fd(), libc::F_SETFL, flags) };
    assert_eq!(blocks(libc::O_NONBLOCK), 0);
    while (&full).write(&[0; 4096]).is_ok() {}
    assert_eq!(blocks(0), 0);
    let limited = start("limited", Stdio::piped());
    let mut stopped = start("stopped", Stdio::inherit());
    let mut unheard = start("unheard", full.into());
    assert!(mark("limited", "monitor") && mark("stopped", "monitor"));

    // SAFETY: a signal to the child of this test
    assert_eq!(unsafe { libc::kill(stopped.id() as i32, libc::SIGTERM) }, 0);
    assert_eq!(stopped.wait().unwrap().signal(), Some(libc::SIGTERM));
    assert!(!mark("stopped", "monitor") && !mark("stopped", "screens"));

    let limited = limited.wait_with_output().unwrap();
    assert_eq!(limited.status.code(), Some(EXIT_CODE));
    let said = String::from_utf8_lossy(&limited.stderr);
    assert!(
        said.contains("a library did not come back in time"),
        "{said}"
    );
    let limit = Duration::from_secs(START_LIMIT_S.into());
    assert!(begun.elapsed() >= limit, "{:?}", begun.elapsed());
    assert!(!mark("limited", "monitor") && mark("limited", "screens"));
    while unheard.try_wait().unwrap().is_none() {
        if begun.elapsed() > 2 * limit {
            unheard.kill().unwrap();
            unheard.wait().unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(unheard.wait().unwrap().code(), Some(EXIT_CODE));
}

/// vstack#200: a thread of vdisplay that panics ends the program, and an output begins anew.
#[test]
fn a_panic_leaves_the_mark_only_where_it_ends_the_program() {
    let dir = tempfile::tempdir().unwrap();
    for (end, stays) in [
        (End::Sender, false),
        (End::Monitor, false),
        (End::Outputs, false),
        (End::Screens, true),
    ] {
        let file = dir.path().join(format!("{end:?}"));
        let mark = StartMark::new(end, file.clone());
        let trial = std::thread::spawn(move || {
            let _trial = mark.put("ours", false).unwrap();
            panic!("what an application does wrong");
        });
        assert!(trial.join().is_err());
        assert_eq!(file.exists(), stays, "{end:?}");
    }
}
