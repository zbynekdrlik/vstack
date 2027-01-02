---
paths:
  - "av/encode/**"
  - "vendor/pixelforge/**"
  - "vendor/pixelforge.patch"
  - "vendor/PIXELFORGE.md"
  - "scripts/pixelforge-copy.sh"
---

# Card encode (vstack#131): H.264 and H.265 written on the graphics card

How to use it is in the crate's documentation (`av/encode/src/lib.rs`, `src/vulkan/mod.rs`). Here is
what the code does not show.

- **The card's tests run by hand, CI has no card.** On dev1 (RTX 2070 SUPER, 580.196.07), with the
  environment of `.claude/rules/card-share.md`:

  ```bash
  cargo nextest run -j 2 -p card-encode --features vulkan --test card
  cargo build --release -p card-encode --features vulkan --bins   # the writer the next line starts
  cargo run --release -p card-encode --features vulkan --example card_encode_latency -- 30 h264   # or h265
  cargo run --release -p card-encode --features vulkan --example card_encode_recording  # a 4:4:4 recording beside a 4:2:0 one
  ```

  They need ffmpeg and fail without it or a card. As in card-share nothing builds them unless they are
  named: `cargo clippy -p card-encode --features vulkan --test card -- -D warnings`.
- **Look for hazards with a validation layer of 1.4.357, not with dev1's 1.3.275.** The old one does not
  follow timeline semaphores: it reports thousands of `SYNC-HAZARD-*-RACING-*` between the copy and the
  encode queue, and a layout for the pictures of another program. The new one reports nothing on the same
  tests, and does report a wait or a barrier that is taken out (tried 22.12.2026). It needs no
  installation: unpack Ubuntu's `vulkan-validationlayers_1.4.357.0-1_amd64.deb` with `dpkg-deb -x`, set
  `VK_LAYER_PATH` to its `usr/share/vulkan/explicit_layer.d`, add its `usr/lib/x86_64-linux-gnu` to
  `LD_LIBRARY_PATH`, and set `VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation VK_LAYER_VALIDATE_SYNC=1`.
  Search the output for `MessageID`. Not `VK_LAYER_ENABLES`: the layer prints a warning about it to the
  standard output, where the tests wait for the writer's `up`.
- **The driver shears the colour of 4:4:4 streams of some widths** (`SettingsError::Sheared444`), the
  library's own RGB conversion included, so it is not our copy. Measured for every even width from 256
  to 320 in both codecs. After a driver update take the check out, encode those widths, and see whether
  it is still needed.
- **pixelforge is our own copy** (`vendor/PIXELFORGE.md`: published 0.16.0 plus `vendor/pixelforge.patch`),
  because Cargo's `[patch]` does not reach the programs that take this crate by a git tag. CI fails when
  the copy is anything else.
  - To change it: edit `vendor/pixelforge`, run `cargo fmt --all`, then `scripts/pixelforge-copy.sh patch`.
  - To raise its version: set the version and the sha256 (from crates.io's index) in
    `scripts/pixelforge-copy.sh` and `vendor/PIXELFORGE.md`, run `scripts/pixelforge-copy.sh write`, mend
    the patch if it no longer applies, set `pfash` in `av/encode/Cargo.toml` to the ash it asks for, look up
    the next point again, and run the card's tests, plain and under validation. When a release has
    constrained baseline itself, lets go of the semaphores of its dropped encoders, says what a decode has lost
    (`.claude/rules/card-decode.md`), and takes quantization maps, go back to crates.io and delete the copy.
- **What is relied on in pixelforge 0.16.0 beyond its documentation:** its input image is in
  `VIDEO_ENCODE_SRC` between two pictures, and the rows below the picture are cleared only once (so our
  barrier starts from that layout, never from `UNDEFINED`); `input_slot` blocks until a picture is done;
  `set_rate_control` refuses more than the first peak. Its RGB converter waits on the CPU for the picture before;
  the end of an encoder waits for the copy queue with its lock held. Look these up again before raising the version.
- **`Use::Record` does not reach a low rate on a hard picture:** on noise at 720p the driver wrote 6.6
  Mbit/s for 3 asked. Only `highest_rate` holds there. `Use::Live` and `Use::Broadcast` keep their rate.
- **The quality level is what costs time, not the references** (RTX 2070 SUPER, H.264, 3840x2160 at 42
  Mbit/s, CBR, four references, one picture after the other, 2.1.2027, streamer measured the same on #249):
  levels 0 to 4 take 10, 11, 12.5, 14 and 24 ms, of which 1.5 are the test's pictures, that lay in the
  computer's memory then. 2 to 4 look the same (PSNR, VMAF), so `Use::Broadcast`
  takes the one below the highest. Compare levels only one picture after the other: at 30 a second the card
  lowers the clock of its encoder from 1305 to 570 MHz and every level seems to take 20 to 26 ms.
- **The map of a broadcast** (`src/vulkan/map.wgsl`, vstack#249, a concert's pictures, 3840x2160): at 42 and 19
  Mbit/s dark flat places get 0.5 and 0.3 dB better, the rest 0.7 and 0.5 dB worse, VMAF loses 0.4 and 0.65.
  At 42, NVENC with its own adaptive quantization gains 0.45 and loses 0.75 of VMAF. Tried there too: squares
  2 coarser (0.3 dB better) and 6 (0.7, but VMAF loses 0.7), and a map by the detail of each square, as
  x264 has it (0.35 dB, VMAF loses 0.55: the bits also go to bright flat places).
  NVIDIA's card takes one number for each 16x16 in a linear image; the encoder takes no longer for it, the
  shader 0.3 ms. The map's tests run on the processor's Vulkan, and in CI under the validation layer.
- **The card has the time for a camera in 4:4:4 beside the program** (strih-snv, RTX 5050, 595.99.02, beside
  the running OBS, 23.12.2026, `card_encode_recording`): 1080p30 at 100 Mbit/s and 4:2:0 at 20 Mbit/s at once
  take p99 10.3 and 9.6 ms, at most 14.4 ms of the 33.
