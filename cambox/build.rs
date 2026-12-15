//! issue 1593: stamp the build's commit into `CAMERA_BOX_BUILD` (semver build metadata).
//!
//! `g<10 hex>` from the git checkout the binary is built in, else from `GITHUB_SHA`, else `nogit`
//! (a source copy without `.git`, e.g. a mutation-testing scratch tree). `src/build_id.rs` turns it
//! into the `--version` line `camera-box X.Y.Z+g<commit>`, so two builds never read the same.

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn is_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn build_id() -> String {
    if let Some(sha) = git(&["rev-parse", "--short=10", "HEAD"]) {
        if sha.len() == 10 && is_hex(&sha) {
            return format!("g{sha}");
        }
    }
    if let Ok(sha) = std::env::var("GITHUB_SHA") {
        let sha = sha.trim().to_ascii_lowercase();
        if sha.len() >= 10 && is_hex(&sha) {
            return format!("g{}", &sha[..10]);
        }
    }
    "nogit".to_string()
}

/// Re-run when HEAD moves: the HEAD file, the ref it names and packed-refs. Only paths that exist
/// are named (a missing path makes Cargo re-run the script on every build).
fn watch_head() {
    let mut paths = Vec::new();
    if let Some(p) = git(&["rev-parse", "--git-path", "HEAD"]) {
        paths.push(p);
    }
    if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"]) {
        if let Some(p) = git(&["rev-parse", "--git-path", &r]) {
            paths.push(p);
        }
    }
    if let Some(p) = git(&["rev-parse", "--git-common-dir"]) {
        paths.push(format!("{p}/packed-refs"));
    }
    for p in paths {
        if Path::new(&p).exists() {
            println!("cargo:rerun-if-changed={p}");
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    watch_head();
    println!("cargo:rustc-env=CAMERA_BOX_BUILD={}", build_id());
}
