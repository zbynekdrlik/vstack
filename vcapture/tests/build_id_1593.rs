//! issue 1593: `vcapture --version` (camera-box's before vstack 1.9.7) names the BUILD, not only
//! the release number.
//!
//! The 12.12.2026 rig ran an unreleased dev build that read `camera-box 1.8.31`, exactly what the
//! 1.8.31 release will read. The version now carries semver build metadata: the commit
//! (`+g<10 hex>`), or `+nogit` for a binary built outside a git checkout.

use std::process::Command;

fn version_line() -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_vcapture"))
        .arg("--version")
        .output()
        .expect("run vcapture --version");
    assert!(out.status.success(), "vcapture --version failed: {out:?}");
    String::from_utf8(out.stdout)
        .expect("utf-8")
        .trim_end()
        .to_string()
}

fn build_part(line: &str) -> String {
    let rest = line
        .strip_prefix("vcapture ")
        .unwrap_or_else(|| panic!("no `vcapture ` prefix: {line:?}"));
    let (version, build) = rest
        .split_once('+')
        .unwrap_or_else(|| panic!("no `+build` metadata in {line:?}"));
    assert_eq!(
        version,
        env!("CARGO_PKG_VERSION"),
        "the release part: {line:?}"
    );
    build.to_string()
}

#[test]
fn the_version_line_carries_the_build_as_semver_metadata_1593() {
    let line = version_line();
    let build = build_part(&line);
    let commit = build.strip_prefix('g');
    let ok = build == "nogit"
        || commit.is_some_and(|c| {
            c.len() == 10
                && c.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
    assert!(ok, "build metadata must be g<10 hex> or nogit: {line:?}");
}

#[test]
fn a_git_checkout_build_names_its_own_commit_1593() {
    let head = Command::new("git")
        .args(["rev-parse", "--short=10", "HEAD"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run git");
    assert!(
        head.status.success(),
        "this test runs in the repo checkout: {head:?}"
    );
    let head = String::from_utf8(head.stdout)
        .expect("utf-8")
        .trim()
        .to_string();
    assert_eq!(build_part(&version_line()), format!("g{head}"));
}
