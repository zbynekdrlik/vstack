---
paths:
  - "av/stream-in/**"
---

# NDI sources into a program that draws (av/stream-in, crate `ndi-in`, vstack#233)

What it does and how to use it is in the crate's documentation (`av/stream-in/src/lib.rs`). Here is what the
code does not show.

- **Written for wall-bridge** (songs-snv, Windows). songplayer has a receiver of its own and can take this one.
  The boxes with Linux (vdisplay) receive with `av-ndi`, which plays by the genlock grid.
- **What both libraries do**, measured on dev1 on 1.1.2027 with nstack 0.7.5 and the closed 6.3.2:
  - `capture_video` of the FrameSync unpacks the picture in nstack (1920 x 1080: 0.7 ms, 3840 x 2160: 4.6 ms and
    now and then up to 127 ms). In the closed library it takes 0.01 ms. That is why each source has a thread.
  - A source that ends and comes back on another port is received again without our help, and a source of
    another name on its old port is not taken. `is_connected` is false as soon as it has gone.
  - The colours of UYVY are those of BT.709 from 16 to 235, also at 640 x 360. Both points of a pair have the
    same colour; that is nearer to the library's own BGRA (1.2 of 255 at most) than a mean between pairs (3 to 5).
  - A source of titles comes as UYVA, and its colours are not multiplied by what they cover.
- **Copying the points to the card costs the most**: 1.5 to 2 ms of the processor for 1920 x 1080 (UYVY), 5 to 7 ms
  for 3840 x 2160. Memory that stays mapped was no faster than `write_buffer_with`, so that is not worth a try.
- **A program fell over at its end** (4 of 4 trials, in NVIDIA's driver) as long as it did not wait for the
  threads. `Receiver` waits when it is dropped, so a program keeps its `Receiver` until its end. A `Live` may go at
  any time.
- **On a busy computer a look finds `Waiting`**: on dev1 with a load of 36 half of all looks, at a quiet moment
  none, 60 new pictures of 60 and 16 µs for the four looks of a drawing. So look at the load before a measurement.
- **The metadata of a picture is read as a text by `grafton-ndi`.** The stand-in keeps what it has lent in a list
  of its own, not there.
- **With real libraries** (each trial with names of its own, and never a source of the rig that is on the air):
  `cargo run --release -p ndi-in --example watch -- SECONDS /WHOLE/PATH "COMPUTER (source)" …`, and beside it
  `cargo run --release -p ndi-stream --example send -- SECONDS NAME PORT /WHOLE/PATH`.
- The lint for Windows runs on Linux, with the usual toolchain:
  `cargo clippy -p ndi-in --all-targets --target x86_64-pc-windows-gnu -- -D warnings`.
