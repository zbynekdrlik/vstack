//! Issue 1487: the vstack source the tests read. vstack#72: this crate is a member of the vstack
//! workspace (`vcapture/`), so the vstack source is the workspace this checkout builds, one directory
//! up; it was cargo's git checkout of the pinned tag while the crate lived in camera-box.
//! Use with `#[path = "support/vstack.rs"] mod vstack;`.

#![allow(dead_code)] // each test binary uses part of this file

use std::path::{Path, PathBuf};

/// The vstack workspace root: the parent of this crate's directory.
pub fn root() -> PathBuf {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = crate_dir
        .parent()
        .expect("vcapture/ sits inside the vstack workspace")
        .to_path_buf();
    assert!(
        root.join("rig/core/Cargo.toml").exists(),
        "{} is not the vstack workspace",
        root.display()
    );
    root
}

/// A path inside the vstack workspace.
pub fn path(rel: &str) -> PathBuf {
    root().join(rel)
}

/// The text of a file inside the vstack workspace.
pub fn read(rel: &str) -> String {
    let p: PathBuf = path(rel);
    read_path(&p)
}

fn read_path(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}
