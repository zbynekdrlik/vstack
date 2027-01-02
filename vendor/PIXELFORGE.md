# pixelforge in vstack (vstack#131)

- **Origin:** the crate `pixelforge` 0.16.0 by Hans Gaiser, as published on crates.io
  (https://static.crates.io/crates/pixelforge/pixelforge-0.16.0.crate, sha256
  `c18b0b4f9aea0273b778e5d9d02242a979a4db469689b9313b33fd1f0992b96f`, as Cargo.lock had it), made from
  commit `77a8dc0c69168e3da61175b557c1e592a9f8e6e8` of https://github.com/hgaiser/pixelforge.
- **Licence:** `BSD-2-Clause AND MIT` as its `Cargo.toml` says; the texts are
  `pixelforge/LICENSE` and, for the pyrowave shaders (MIT), `pixelforge/shader/pyrowave/LICENSE`.
- **`pixelforge/`** is every file of the package, with `pixelforge.patch` applied and nothing else.
  Nothing is left out: `src/lib.rs` names a file in `tests/`, and `cargo fmt --all` reads all targets.
- **`pixelforge.patch`** adds H.264 constrained baseline (`EncodeConfig::h264_constrained_baseline`):
  `profile_idc` 66 with constraint flags 0 and 1, no CABAC, no 8x8 transform, the level by the
  profile's own bit rates, and an error for 4:4:4 or B pictures. 0.16.0 writes High at the lowest.
  It also adds `VideoContext::destroy_retired_semaphores` (vstack#153): 0.16.0 keeps two or three
  semaphores of every encoder that is gone until the context goes, each an open file with NVIDIA's driver.
  And decoding says what was lost (vstack#229): `Decoder::settle` waits for the pictures in flight and
  reports for each whether reference pictures before it are missing (a jump of H.264's `frame_num`, or
  an SPS that changes between two IDRs and takes the references with it) and whether the card
  decoded all of it (result status queries; only the status "complete" is, because an NVIDIA driver
  says another positive number, which is not documented, for spoiled data). The references of a stream with losses stay within what it
  declares; in 0.16.0 they pile up until no slot is free, and decoding ends. `Decoder::tells_complete`
  says whether the card answers such a query at all. Parameter sets are checked against the limits of
  the standard where they are read (0.16.0 counts on with what it gets, and holds back as many pictures
  as a stream claims), streams cropped at the left or the top are refused (0.16.0 shows the wrong part),
  so are those smaller than the card decodes, and the buffers of the coded data go with their session.
  Another PPS only replaces the parameters of the session (0.16.0 begins a new session and loses every
  reference), and scaling matrices in a PPS without 8x8 blocks are seen and refused.
  And H.264 takes a quantization map with each picture (vstack#249, `EncodeConfig::quantization_map`,
  `VK_KHR_video_encode_quantization_map`): `InputSlot::quantization_map` is an image beside the input
  image, in which the caller writes for each square what is added to its QP. Only delta maps, only with
  pictures in YUV. `VideoContext::quantization_map_support` says what the card takes. 0.16.0 has none of it.
- **It stays in this repository** (owner, 26.12.2026, vstack#131) and is not offered: this machine's
  GitHub account can only read the author's project. 0.18.1 has none of the first three changes.

`scripts/pixelforge-copy.sh check` proves the second and third point against crates.io; CI's `Lint` runs
it. How to change the copy or raise the version: `.claude/rules/card-encode.md`.
