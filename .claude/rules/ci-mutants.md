---
paths:
  - ".github/workflows/**"
  - ".cargo/mutants.toml"
  - "Cargo.toml"
  - ".config/nextest.toml"
---

# CI and mutation testing (vstack#6)

- `cargo mutants --shard k/n` counts from 0: k runs 0..n-1, and `n/n` exits 1.
- The diff gate runs 8 shards (`mutants-shard`, 4 until vstack#91), `--sharding round-robin` since vstack#97 (the default slice put a change's cambox mutants, ~60 s each on CI, all in one shard past its 20 min cap), and one gathering job named `Mutation Testing (diff)`,
  the required check. A moved module often has mutants that only a test of the app it came from killed
  (vstack#192: `Track::silence`): look for each public function's own test before the push. A hook refuses
  a local run of the whole gate; one function goes with `cargo mutants -f <file> --re <function>`. Kill
  what is left with unit tests in vstack, or split the batch across tags. Never lower the cap.
- CI pins `cargo-mutants@27.1.0`. Run the same version locally (`~/.local/bin/cargo-mutants`,
  the release tarball): 25.x lacks mutant kinds such as "delete field … from struct expression",
  so an older local run passes what CI fails. Bump the pin and the local copy together.
- A missed mutant that no test can catch is excluded in `.cargo/mutants.toml` with an anchored
  `exclude_re` and a comment proving it is equivalent. Pin it to `line:col` when the same function
  has caught mutants, and diff `--list` with and without `--no-config` to prove only it is gone.
  Otherwise write the test. A trait impl's mutant name is the full path
  (`<impl drm::buffer::PlanarBuffer for Packed<'_>>::pitches`): match it with
  `<impl [a-z:]*Trait for Name<[^>]*>>` inside a TOML literal string, never a literal `'_`
  (it ends the string). Line:col pins move with every edit above them: re-pin after a split.
- `git diff origin/main...HEAD > d.diff` leaves out untracked files: commit (or `git add -N`) a
  new source file before a local `--in-diff` run, or its mutants are silently not tested.
- cargo-mutants builds in copies of the tree with a cold target dir: `Swatinem/rust-cache` does
  nothing in a mutants job.
- `--baseline=skip` only where a job before it proved the tree green (`needs: [test]`). The
  on-demand full sweep runs the baseline, so exit 4 fails it instead of passing vacuously.
- A change that touches only `#[cfg(test)]` or non-Rust files gives "No mutants to filter", exit 0.
  Prove a new mutants config on a real diff locally (`git diff <old> -- file > d.diff`,
  `cargo mutants --in-diff d.diff --all-features -- --all-targets`).
- Root `[profile.*]` applies only to builds inside a vstack checkout (camera-box and obs build
  the FFI archive there). Cargo ignores it for an app that pulls vstack as a git dependency.
- Each new required CI job: ask airuleset by peer to add it to the `main requires CI` ruleset.
- A new workspace crate gets its own `cargo nextest run --locked -p <crate>` step in the `Test`
  job (each crate is tested alone, as an app that pins it builds it). The coverage job's
  `--workspace` run does not replace it. Exception: `vcapture` (the capture program, ~2800 tests, its own
  inputs) runs alone in its own `Test (cambox)` job, which `mutants-shard` also needs before it
  skips the baseline (vstack#72, `.claude/rules/vcapture.md`).
- A moved test can pass for the wrong reason. When a test asserts `None` from a function with
  several early returns, check which return fires. vstack#8 batch 3 found a band test that
  `square_span` rejected before the band check ran.

- Device-bound code (a V4L2 stream, an ioctl wrapper) cannot be mutated usefully in CI, which has no device. First move its decisions and counters into pure, tested types (vstack#8: `CaptureTally`, `ControlReport::has_issues`). Then exclude only the plumbing that is left, by function, with a comment that says it is device-bound, not equivalent. Diff `--list` with and without `--no-config` to prove the excludes match only missed or unviable mutants.
- A loop counter mutated `+=` to `*=` from 0 hangs the test, and the gate reports a TIMEOUT that fails the shard after 240 s. Write the loop with `step_by` so that mutant does not exist.
- A mutant that makes a bounded loop endless can kill a CI shard with no mutant reported: if each turn allocates (a test fake's call log, a closure's Vec), the runner VM runs out of memory and GitHub logs "The runner has received a shutdown signal" well before the 120 s per-mutant timeout. Locally it passes on a big box. Reproduce with `ulimit -v 8000000` and `--shard N/4`, then grep `mutants.out/log` for "memory allocation". Fix it in the test double: cap its calls and `std::process::abort()` past the cap (vstack#8, `MAX_FAKE_CALLS` in `av/ndi/src/ndi_gate_tests.rs`).
- Each mutant runs under the nextest profile `mutants` (`NEXTEST_PROFILE=mutants` in both mutation workflows; set it locally too). The profile's `default-filter` keeps live, CPU-hungry benches (vstack#38's `jxs_resend_bench`, 10 s and every test thread) out of the per-mutant suite. The units such a bench drives need their own unit tests that kill the mutants.
- **Never run local mutants under `nice`.** `the_packet_thread_runs_on_the_configured_nice_and_slice` asks for nice 5 and cannot raise it from 10, so it fails on every mutant and each one reads `caught`. On 20.12.2026 `nice -n 10 cargo mutants` passed 30 of 30 locally and CI missed 3 of them (PR 116). A local run is believed only when `caught` names more than one test: `grep -h FAIL mutants.out/log/*` shows them.
- **Never set `CARGO_TARGET_DIR` for local mutants with more than one job** (`env -u CARGO_TARGET_DIR cargo mutants ...`). The copies then build into one folder and run each other's tests, so a mutant that nobody notices reads `caught`. On 1.1.2027 the local run said 48 of 48, and CI found `delete field look` in `Composer::shadow` missed.
- **Memory: run mutants locally with `--jobs 1`** (and the `mutants` profile's 2 test threads). A live-codec test process holds 1.5-3 GB. On 30.11.2026 `--jobs 2` with a test per CPU filled dev1's 32 GB, the OOM killer hit other accounts and every session froze. This account now has a 12 GB cap, and past it its own processes are killed.
- Prefer making such a loop bounded in the product code when its turns are countable: vstack#38's `FrameAssembler::deliver` turns at most once per slot (`for _ in 0..slots`), so the `oldest -> Some(0)` mutant ends instead of filling the runner's memory.
- cargo-mutants 27.1.0's `exclude_re` (config and `-E`) does not drop "delete field X from struct Y expression" mutants. For an equivalent one, set that field as a statement after the struct expression (`a.size = ...`), with a comment saying why (vstack#45, `set_current_thread_slice_ns`).
- **A test that fails in cargo-mutants' copy of the tree makes every mutant look caught.** cargo-mutants builds in a copy without `.git`, so `build_id_1593`'s `a_git_checkout_build_names_its_own_commit_1593` always failed there. A mutant no real test catches was counted as caught (vstack#119, 21.12.2026: `replace run_power_button_loop with ()`). The `mutants` profile leaves that test out. When a mutant's "caught" looks too easy, read which test failed in `mutants.out/log/<mutant>.log`.
- `jxs_send::tests::a_1080p_stream_splits_its_slowest_frame_and_prices_the_readings` asserts `probe_ns_max < 5 ms` and fails on a loaded box (a parallel nextest or cargo build): a local `cargo mutants` baseline run beside other work dies on it ("cargo test failed in an unmutated tree"). Once the tree was proven green by a quiet full run, use `--baseline=skip` locally (vstack#58). `jxs_resend_bench::tests::a_33_ms_reserve_recovers_bursts_that_today_conceals` (real 1080p encode, decode and loopback timing) fails the same way: a clean frame lands late (`clean_damaged: 1`, `clean_max_ms` ~80). Both failed on main and on the vstack#121 branch while vcapture's suite ran beside them, and both passed alone. Run `camera-box-jxs` alone, never in parallel with vcapture's suite or a workspace clippy. Judge a failure of these two only from a quiet run (vstack#121, 21.12.2026).
- cargo-mutants skips only a plain `#[cfg(test)]` module: `#[cfg(all(test, feature = "jxs"))]` gets its test helpers mutated (missed mutants in a `tests::run` loop, vstack#58). Gate the parent module on the feature and keep `#[cfg(test)]` on the tests. Bit-packed flags (`1 << 63 | a << 48 | ...`) give equivalent `|`/`^` mutants: keep such a value in a `Mutex<Option<T>>` instead.
- **Runners are pinned to `ubuntu-24.04` (vstack#67, 9.12.2026):** `ubuntu-latest` moved to the ubuntu-26.04 image (20261207), where some runners' `apt-get update` fetched only packages.microsoft.com (no Ubuntu archive), so `nasm`/`libasound2-dev` were "Unable to locate" and a random job failed in 3 runs out of 4. 24.04 is also the boxes' release (noble). Move to a newer image only on purpose, with one full green run.
- **cambox mutants (vstack#91):** camera-box's whole suite (2912 tests) takes 473 s at the
  `mutants` profile's 2 threads, so every cambox mutant hit the 120 s timeout (run 50030646999;
  camera-box itself ran mutants only on demand). The `mutants` profile's `default-filter` in
  `.config/nextest.toml` leaves out the cambox tests of 0.5 s or more, listed by name (fixture
  decodes, the painter, the 8-hour benches): the rest runs in ~40 s on dev1. They still run in
  `Test (cambox)`. A mutant only such a slow test kills shows as MISSED: write a fast unit test
  for it. A new slow cambox test, or a TIMEOUT again: re-measure with `NEXTEST_PROFILE=mutants
  cargo nextest run -p vcapture --all-features --all-targets --status-level pass` and regenerate
  the list.
- **The diff gate's per-mutant timeout is 240 s (vstack#97):** cargo-mutants' two build dirs each
  start their FIRST test phase cold: nextest ran its first test 106-110 s after the phase began
  (2-3 s on every later mutant), so at 120 s the first two mutants of a shard had ~15 s of tests
  and a caught mutant (failed at 13.6 s) still read TIMEOUT (run 50359049580). Before raising it
  again, read the timed-out mutant's log in the `mutants-out-N` artifact: nextest's `Summary [t]`
  against the phase's 240 s tells the cold start from a slow or hung test.
- cargo-mutants also mutates the operators in module-level `const` items, with no `in <fn>` suffix on the mutant's name. An OR of flags with no bit in common (`EFD_CLOEXEC | EFD_NONBLOCK`) gives the same value with `^`. Exclude it in `.cargo/mutants.toml` with that reason, pinned by the file and the exact operator (vstack#97).
