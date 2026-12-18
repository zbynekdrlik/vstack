//! vstack#72: every program camera-box's rig scripts run from the pinned `probe-tools` release
//! is built into that tarball by vstack's CI. camera-box named `genlock-jitter-report` and
//! `phase-sync-active-floor-gate` after v1.9.0 shipped without them (15.12.2026).

use std::path::Path;

/// The bins the `release-cambox` job puts in `vcapture-probe-tools-linux-amd64.tar.gz`, read from its
/// `gates="…"` line and its explicit `--bin` builds.
fn probe_tools_bins() -> Vec<String> {
    let ci = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.github/workflows/ci.yml");
    let text = std::fs::read_to_string(&ci).expect("vstack's ci.yml");
    let gates = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("gates=\""))
        .and_then(|l| l.strip_suffix('"'))
        .expect("the probe-tools gates line");
    gates.split_whitespace().map(str::to_owned).collect()
}

#[test]
fn probe_tools_carry_every_program_the_rig_scripts_run() {
    let bins = probe_tools_bins();
    for want in [
        "genlock-jitter-report",
        "phase-sync-active-floor-gate",
        "ndi-recv-probe",
        "obs-watchdog-gate",
    ] {
        assert!(
            bins.iter().any(|b| b == want),
            "{want} not in probe-tools: {bins:?}"
        );
    }
}

#[test]
fn every_probe_tools_gate_is_a_bin_of_the_crate() {
    let manifest =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
            .expect("cambox's Cargo.toml");
    for b in probe_tools_bins() {
        assert!(
            manifest.contains(&format!("name = \"{b}\"")),
            "{b} is packed into probe-tools but is no [[bin]] of camera-box"
        );
    }
}
