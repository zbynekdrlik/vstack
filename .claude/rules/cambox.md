---
paths:
  - "cambox/**"
---

# cambox: camera-box's capture program and measuring tools (vstack#72)

- Package, binary and lib keep camera-box's names (`camera-box`, `camera_box`, features `probe`
  and `jxs`). Imported with its history from camera-box@50571bddc2 (release v1.8.32) by
  `git filter-branch --index-filter` (crate paths only, moved under `cambox/`) and one merge
  commit. The import's second parent `e4191ff5fc` is the imported freeze tree.
- `camera-box --version` prints `X.Y.Z+g<10 hex>`: the workspace version plus vstack's commit
  (`build.rs` runs `git rev-parse` in the checkout, else `GITHUB_SHA`, else `nogit`). The installers
  and rig gates read it; keep the format.
- Tests read files from camera-box that never enter vstack's history: `vendor/` (the OBS and
  DistroAV C of the 29 parity tests) and five rig scripts. `scripts/fetch-cambox-vendor.sh` puts the
  freeze commit's copies into gitignored `cambox/vendor/` and `cambox/scripts/`; run it once before
  `cargo nextest run -p camera-box --all-features` (CI does). A new test that reads another
  camera-box file: add the path to the script's list and to `.gitignore`, or the test fails.
- The Test job also needs ffmpeg (`recording_decode`), libsimde-dev and libv4l-dev. CI installs the
  static ffmpeg by `scripts/install-ci-ffmpeg.sh`; locally the system ffmpeg works.
- One workspace links one `alsa-sys`: cambox uses `alsa` at vdisplay's cpal version (0.11). Moving
  vdisplay's cpal moves cambox's `alsa` with it.
- The capture program's gates are their own jobs: `Test (cambox)` (about 2900 tests, ~3 min on 16
  cores), `Code Coverage (cambox)` (47 % of `cambox/src` lines, camera-box's floor and ignores; the
  workspace 93 % job excludes camera-box), `Build (cambox, ubuntu-22.04)` (glibc 2.35, the release
  tarballs) and the windows-2022 probe build. The release-tag waits for all four.
- Mutation: camera-box's `-e` / `--exclude-re` set is in `.cargo/mutants.toml`, anchored to
  `cambox/src`. camera-box ran mutants only on demand, so cambox code that was never gated meets the
  diff gate the first time vstack edits it: expect to write tests for what an edit touches.
- `scripts/mutants-diff.sh` diffs `cambox/` against the imported freeze while the base lacks the
  import, so the import PR mutated only vstack's own edits; afterwards every diff is plain.
- This account cannot install `llvm-tools-preview` (the shared toolchain in /opt): coverage is
  measured on CI only.
- Not here: the box setup and systemd units (camera-box / mediabox), the rig tooling and its
  harness tests (dcontroller), the vendored OBS tree (obs). A release-blocking camera-box fix
  comes as a vstack issue.
