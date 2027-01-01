---
paths:
  - "av/decode/**"
  - "vendor/pixelforge/src/decoder/**"
---

# Card decode (vstack#229): H.264 on the graphics card into a share

What the crate does and what it cannot see is in its documentation (`av/decode/src/lib.rs`), the
change of the library in `vendor/PIXELFORGE.md`. Here is what the code does not show.

- **The card's tests run by hand, CI has no card.** On dev1 (RTX 2070 SUPER, 580.196.07), with the
  environment of `.claude/rules/card-share.md`:

  ```bash
  cargo nextest run -j 2 -p card-decode --test card
  cargo clippy -p card-decode --test card -- -D warnings     # nothing else builds or lints it
  ```

  With more at once, opening the card takes some 20 s and the tests get slow. Most of them make their
  stream with `card-encode`, so the card must encode too. Run them before a release that changes
  `av/decode/` or the decoder of `vendor/pixelforge`, plain and under the validation layer.
- **Under the validation layer** set `VK_LAYER_SYNCVAL_SHADER_ACCESSES_HEURISTIC=1` as well: without it
  the layer says nothing of a missing barrier in front of a compute shader (tried 1.1.2027 with
  1.4.357: the barrier before the scaling taken out, silent without it, `SYNC-HAZARD-READ-AFTER-WRITE`
  with it). Look for `MessageID` in the output, the tests pass in spite of it.
- **On a computer of the rig:** `cargo test --release -p card-decode --test card --no-run`, copy the
  program to `/dev/shm` and start it with `--test-threads 1 --nocapture`. It needs nothing beside it.
  The test with spoiled data (`--skip spoiled` leaves it out) could take the card away from the programs
  that run there: ask whose they are.
- **What a card says of spoiled data is its own.** NVIDIA's driver 580.196.07 gives the query of a
  spoiled picture the status 1000331003, which no header or document names. Only
  `VK_QUERY_RESULT_STATUS_COMPLETE_KHR` counts as complete.
- **AMD's driver gives no status for a decode** (Mesa 26.0.0 and `main` of 1.1.2027,
  `radv_physical_device.c`: `queryResultStatusSupport` only for a queue that encodes). So there
  `finds_spoiled()` is false, and the test with spoiled data wants `Whole`. Look again with a newer Mesa.
- **A short unit slips by:** cut to 20 bytes, a picture came back as complete, and was wrong.
- **The pictures to compare with** (`tests/data/ffmpeg.txt`) are ffmpeg's: one Adler-32 for each, made
  with the command in `tests/card/stream.rs`. Most streams are the library's own
  (`vendor/pixelforge/tests/data`), the four in `tests/data` are x264's of ffmpeg's `testsrc2`.
