//! Every integration test of this crate, in one program (vstack#135). A new test file needs its
//! `mod` line here. Run them with `cargo nextest`, as CI does: it gives each test a process of its
//! own, and `decoder_cores` finds the decoder's threads by name in its process.
#![cfg(target_os = "linux")]

mod abi;
mod decoder_cores;
mod loopback;
mod send_loopback;

/// Cargo does not find a new file here by itself: without its `mod` line it would never run.
#[test]
fn every_test_file_has_its_mod_line() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/it");
    for entry in std::fs::read_dir(dir).unwrap() {
        let file = entry.unwrap().file_name().into_string().unwrap();
        let name = file.trim_end_matches(".rs");
        let line = format!("mod {name};");
        assert!(
            name == "main" || include_str!("main.rs").lines().any(|l| l == line),
            "tests/it/{file} has no `{line}` in main.rs: it never runs"
        );
    }
}
