//! Regression guards for #185 — the Tier-0 local pre-push gate must NOT compile the heavy
//! `probe` feature, so the shared dev1 `target/` stays bounded (it ballooned to 18 GB and filled
//! the disk to 93% because the local cheap-checks ran with `--all-features`, pulling
//! qrcode/rqrr/image/drm/lz4_flex + 5 extra probe `[[bin]]` targets into the single shared cache,
//! which cargo never GCs — rust-lang/cargo#5026).
//!
//! The invariant: EVERY integration test that imports `camera_box::probe::…` is gated with
//! `#[cfg(feature = "probe")]` on its `mod` line in `tests/it/main.rs` (vstack#135: one program).
//! A file without a `mod` line would never be compiled, so that fails here too. An UNGATED probe test forces a default-feature
//! `cargo clippy --all-targets` / `cargo test --no-run` to compile the probe feature (to satisfy
//! the import), which re-balloons `target/`. The probe tests still run on CI, which builds with
//! `--all-features` (ci.yml).
//!
//! vstack#72: camera-box's second invariant (its CLAUDE.md "Local Build Policy" gate block) stayed
//! with camera-box's CLAUDE.md; vstack has no such local gate.
//!
//! This test reads repo files only (no probe code), so it runs on the DEFAULT feature set.

use std::fs;
use std::path::Path;

fn manifest_dir() -> String {
    env!("CARGO_MANIFEST_DIR").to_string()
}

/// True if the file's source references the probe module (`camera_box::probe`).
fn uses_probe_module(src: &str) -> bool {
    src.contains("camera_box::probe")
}

/// The attributes above `mod <name>;` in `main` (whitespace removed), or None without that line.
fn mod_attributes(main: &str, name: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = main.lines().map(str::trim).collect();
    let at = lines.iter().position(|l| *l == format!("mod {name};"))?;
    Some(
        lines[..at]
            .iter()
            .rev()
            .take_while(|l| l.starts_with("#["))
            .map(|l| l.replace(' ', ""))
            .collect(),
    )
}

#[test]
fn every_probe_using_integration_test_is_probe_gated() {
    let tests_dir = format!("{}/tests/it", manifest_dir());
    let main = fs::read_to_string(format!("{tests_dir}/main.rs")).expect("read main.rs");
    let mut offenders: Vec<String> = Vec::new();

    for entry in fs::read_dir(&tests_dir).expect("read tests/it/ dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        if name == "main" {
            continue;
        }
        let attributes = mod_attributes(&main, &name).unwrap_or_else(|| {
            panic!(
                "tests/it/{name}.rs has no `mod {name};` line in tests/it/main.rs: it never runs"
            )
        });
        // Don't inspect this guard itself — it references the literal "camera_box::probe"
        // string in its own logic/strings, not as a real import.
        if path.file_name().and_then(|n| n.to_str()) == Some("local_build_policy_bounds_target.rs")
        {
            continue;
        }
        let src = fs::read_to_string(&path).expect("read test file");
        if uses_probe_module(&src) && !attributes.iter().any(|a| a == "#[cfg(feature=\"probe\")]") {
            offenders.push(
                Path::new(&path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }

    assert!(
        offenders.is_empty(),
        "These integration tests import `camera_box::probe` but are NOT `#[cfg(feature = \"probe\")]`-gated:\n  {}\n\
         An ungated probe test forces the LOCAL Tier-0 cheap-checks (clippy --all-targets / test --no-run) to \
         compile the heavy `probe` feature, re-ballooning the shared dev1 target/ (#185). Add \
         `#[cfg(feature = \"probe\")]` above its `mod` line in tests/it/main.rs. CI (--all-features) still runs them.",
        offenders.join("\n  ")
    );
}
