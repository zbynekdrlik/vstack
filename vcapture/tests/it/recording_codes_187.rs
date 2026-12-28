//! vstack#187: a recording in which no camera burns its number is read the fast way, and nothing on
//! it is lost. CI only (probe).
//!
//! `tests/fixtures/recording-codes-187/strih-14-pictures.mkv` is the strih's recording of the
//! release run of 28.12.2026, its pictures 4213 to 4226, luma only, without loss (x264, qp 0). Each
//! carries the painter's two codes, the strih's burn and the painter's two small marks, and no
//! camera's burn. On picture 12 the plain read misses one of the small marks, the robust one finds
//! it. `strih-14-pictures.frames.json` is what the probe tools of v2.5.0 read, every picture the
//! robust way.

use std::path::PathBuf;
use std::process::Command;

fn fixture(name: &str) -> PathBuf {
    [
        env!("CARGO_MANIFEST_DIR"),
        "tests",
        "fixtures",
        "recording-codes-187",
        name,
    ]
    .iter()
    .collect()
}

fn json(path: &std::path::Path) -> serde_json::Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The number behind `key=` on `line`.
fn field(line: &str, key: &str) -> u64 {
    line.split(&format!("{key}="))
        .nth(1)
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("{key}= in {line}"))
}

#[test]
fn a_recording_without_a_cameras_burn_is_read_the_fast_way_with_the_same_result_187() {
    let dir = tempfile::tempdir().expect("scratch dir");
    let partial = dir.path().join("strih.json");
    let out = Command::new(env!("CARGO_BIN_EXE_recording-verdict"))
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .args(["--extract-partial", "strih", "--capture-fps", "30"])
        .arg("--strih")
        .arg(fixture("strih-14-pictures.mkv"))
        .arg("--out")
        .arg(&partial)
        .output()
        .expect("recording-verdict");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert_eq!(
        json(&partial)["frames"],
        json(&fixture("strih-14-pictures.frames.json")),
        "what the robust way reads: {text}"
    );
    let done = text
        .lines()
        .rfind(|l| l.contains("recording analysis complete"))
        .unwrap_or_else(|| panic!("a last line of the analysis in {text}"));
    assert_eq!(
        (
            field(done, "fast_path_frames"),
            field(done, "robust_fallback_frames")
        ),
        (3, 11),
        "the first ten tell what the pictures carry; of the four after them only picture 12, where \
         the plain read misses a mark, is read again: {done}"
    );
}
