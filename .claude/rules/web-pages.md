---
paths:
  - "av/web/**"
---

# Web pages (vstack#198): Chromium as a source of picture and sound

How to use it is in the documentation of the two crates (`av/web/src/lib.rs`,
`av/web/chromium/src/lib.rs`). Here is what the code does not show.

- **Two crates, and `web-chromium` is outside of the workspace.** Its build downloads Chromium (1.9 GB
  unpacked), and vstack builds its workspace with all features in most CI jobs. So nothing you run at the
  root sees it: in `av/web/chromium` run `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and
  `cargo test` by hand, with `CEF_PATH=~/cef`. CI does it in its own job.
- **Every version bump has a third place:** `version` in `av/web/chromium/Cargo.toml`, then there
  `cargo update -p web-chromium -p web-source -p rig-core --offline`.
- **What `Pages` decides goes into `web-source`,** where it is tested without a browser and under the
  mutation tests. What `web-chromium` does is shown by its browser test, about two minutes, most of them waiting.
- **`cef` is pinned to one version,** because another one is another Chromium. The applications have to
  name the same.
- **`Ticks::now()` counts in 100 ns and `grid_ns` in ns.** Chromium's header says that the time of a sound
  counts from the Unix epoch; on Linux it is `CLOCK_MONOTONIC` in ms.
- **Chromium gives no sound while a page is silent** and loses the beginning of the next one, so each page
  hums (`HUM` in `handlers.rs`). Only without that is a silent page without packets.
- **Drawing on the card cannot be tried on dev1:** with NVIDIA's driver and a pretended screen (Xvfb) its
  graphics process crashes (29.12.2026). It needs a computer with a real screen, such as a strih.
- **The first samples of a sound swing** for some ms around their value. A test that compares loudness
  waits, or tells its sounds apart by the two sides.
- **When X ends, Chromium leaves within some 20 ms with the code 0** (`X connection error received` in its
  log), and nothing in the program runs any more. So what is to be known about it has to be in the store
  before (`Trial`), and systemd's next start mostly finds no X server yet. `tests/end_of_x.rs` shows it with
  Xvfb and without a card, because no page answers there.
