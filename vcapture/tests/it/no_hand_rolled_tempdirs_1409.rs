//! Issue 1409: no test harness may hand-roll a pid-named scratch path under the OS temp dir.
//!
//! `temp_dir().join(format!("…-{}", process::id()))` is the same path for every thread of one
//! test binary (two tests can share it), and a helper that never removes it leaves one dir per
//! run in /tmp on dev1 and on the CI runners. A test takes its scratch dir from
//! `tempfile::tempdir()` and keeps the `TempDir` alive for the test, so Drop removes it.
//!
//! The ALLOWLIST names the files that still build such a path but remove it themselves (a Drop
//! guard, or a `remove_dir_all` / `remove_file` at the end of the test), or that must stay
//! std-only with the `{tag}-{pid}-{counter}` pattern. A file leaves the list once it no longer
//! matches; the second test fails on a stale entry.
//!
//! Std-only on purpose: it reads the test sources as text and runs no other code.

use std::fs;
use std::path::{Path, PathBuf};

/// Files allowed to keep a pid-named temp path, as `"<file under tests/>: <why it does not leak>"`.
const ALLOWLIST: &[&str] = &[
    "it/aux_sender_budget_879.rs: every workdir() caller removes it at the end",
    "it/av_run_recording_1404.rs: the test removes its dir at the end",
    "it/burn_regions_cpp_parity_1370.rs: cpp_placements() removes its dir",
    "it/drm_output_audio_1424.rs: std-only, a {tag}-{pid}-{counter} dir compile_and_run() removes",
    "it/drm_output_retry_1424.rs: std-only lift: pid + counter, compile_and_run() removes its dir",
    "it/drm_output_view_mv_budget_1346.rs: the test removes its workdir at the end",
    "it/genlock_audio_buffering_wiring_1367.rs: the lift removes its scratch dir",
    "it/harness_genlock_jitter_report.rs: each test removes its temp log",
    "it/qpsk_channel_pick_parity_1367.rs: a Drop guard removes the dir",
    "it/recording_decode.rs: both tests remove their dir",
    "it/recording_verdict.rs: one test removes its dir, the other never creates one",
];

/// Split an allowlist entry into (file, reason).
fn entry(e: &str) -> (&str, &str) {
    e.split_once(": ")
        .expect("an allowlist entry reads \"<file>: <reason>\"")
}

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// Every `.rs` file under `tests/`, as a path relative to `tests/` with `/` separators.
fn test_sources() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack = vec![tests_dir()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read the tests dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let rel = path
                    .strip_prefix(tests_dir())
                    .expect("under tests/")
                    .to_string_lossy()
                    .replace('\\', "/");
                let text = fs::read_to_string(&path).expect("read a test source");
                out.push((rel, text));
            }
        }
    }
    out.sort();
    out
}

/// True when the source builds a pid-keyed path and also reaches the OS temp dir: a code line
/// (not a `//` comment) calls `process::id()`, and some code line names `temp_dir` or a literal
/// `/tmp/` path.
fn builds_pid_temp_path(src: &str) -> bool {
    // Spelled in pieces so this file never matches itself.
    let pid = concat!("process", "::id()");
    let tmp = [concat!("temp", "_dir"), concat!("/", "tmp/")];
    let code: Vec<&str> = src
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect();
    code.iter().any(|l| l.contains(pid)) && code.iter().any(|l| tmp.iter().any(|t| l.contains(t)))
}

#[test]
fn no_test_hand_rolls_a_pid_named_temp_dir_1409() {
    let offenders: Vec<String> = test_sources()
        .into_iter()
        .filter(|(rel, text)| {
            builds_pid_temp_path(text) && !ALLOWLIST.iter().any(|e| entry(e).0 == rel)
        })
        .map(|(rel, _)| rel)
        .collect();
    assert!(
        offenders.is_empty(),
        "issue 1409: these tests/ files build a pid-named path under temp_dir() — take the \
         scratch dir from tempfile::tempdir() and keep the TempDir alive for the test \
         (or, for a std-only lift, use pid + counter with a Drop cleanup and add it to the \
         allowlist with its reason): {offenders:?}"
    );
}

#[test]
fn the_allowlist_names_only_files_that_still_need_it_1409() {
    let sources = test_sources();
    let mut stale = Vec::new();
    for e in ALLOWLIST {
        let (name, reason) = entry(e);
        assert!(
            !reason.trim().is_empty(),
            "issue 1409: {name} needs a reason"
        );
        match sources.iter().find(|(rel, _)| rel == name) {
            Some((_, text)) if builds_pid_temp_path(text) => {}
            _ => stale.push(name),
        }
    }
    assert!(
        stale.is_empty(),
        "issue 1409: these allowlist entries are gone or no longer build a pid temp path — \
         remove them from the allowlist: {stale:?}"
    );
}

#[test]
fn the_detector_sees_the_hand_rolled_shape_and_ignores_comments_1409() {
    let pid = concat!("process", "::id()");
    let tmp = concat!("temp", "_dir");
    let leaking = format!("let d = std::env::{tmp}().join(format!(\"x-{{}}\", std::{pid}));");
    assert!(builds_pid_temp_path(&leaking));
    let commented =
        format!("// never std::env::{tmp}() + std::{pid}\nlet d = tempfile::tempdir();");
    assert!(!builds_pid_temp_path(&commented));
    let tag_only = format!("let tag = format!(\"t-{{}}\", std::{pid});");
    assert!(!builds_pid_temp_path(&tag_only));
    let literal_tmp = format!("let p = PathBuf::from(format!(\"/tmp/x-{{}}\", std::{pid}));");
    assert!(builds_pid_temp_path(&literal_tmp));
}
