//! vstack#154: which marks stay when the process ends under them. The process is this test once more.
#![cfg(target_os = "linux")]

use av_ndi::start_mark::{End, StartMark, EXIT_CODE, START_LIMIT_S};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command};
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
    let start = |process: &str| -> Child {
        let folder = dir.path().join(process);
        std::fs::create_dir(&folder).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "only_what_took_too_long_leaves_its_mark"])
            .env(FOLDER, folder)
            .stderr(std::process::Stdio::piped())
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
    let (limited, mut stopped) = (start("limited"), start("stopped"));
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
}
