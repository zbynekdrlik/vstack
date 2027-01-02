# vstack

Shared video libraries. Start with `docs/HANDOVER.md`.

## Playbook router

- CI, mutation testing, profiles → `.claude/rules/ci-mutants.md` (auto-loads on its `paths:`)
- JPEG XS send pacing, congestion, its bench → `.claude/rules/jxs-pace.md` (auto-loads on its `paths:`)
- frame tap: the camera's frames for another process (av/tap, vstack#114) → `.claude/rules/frame-tap.md` (auto-loads on its `paths:`)
- card share: pictures on the graphics card for other programs (av/share, vstack#131), its tests on a real card → `.claude/rules/card-share.md` (auto-loads on its `paths:`)
- Spout: pictures for and from other programs on the same Windows computer (av/spout sends, av/spout-in receives, vstack#220, #223), the Windows tests → `.claude/rules/spout.md` (auto-loads on its `paths:`)
- layers: films, letters and live pictures put together into one on the graphics card (av/layers, vstack#223) → its documentation in `av/layers/src/lib.rs`
- a card for a program that draws with wgpu (av/gpu-card) and letters for it (av/lettering, vstack#223) → the documentation in their `src/lib.rs`
- films and photos: Resolume's DXV3, JPG and PNG as textures for a card (av/film, vstack#223) → `.claude/rules/films.md` (auto-loads on its `paths:`)
- card encode: H.264 and H.265 written on the graphics card (av/encode, vstack#131), its tests and measurements on a real card → `.claude/rules/card-encode.md` (auto-loads on its `paths:`)
- card decode: H.264 from a stream into a share, with every fault said (av/decode, vstack#229), its tests on a real card → `.claude/rules/card-decode.md` (auto-loads on its `paths:`)
- card compute: compute shaders on the graphics card (av/compute, vstack#194), its tests under the validation layer → `.claude/rules/card-compute.md` (auto-loads on its `paths:`)
- recording file: Matroska with H.264/H.265 and AAC/PCM, the thread of the disk, deleting the oldest (av/recording, vstack#196, #252) → `.claude/rules/recording-file.md` (auto-loads on its `paths:`)
- pieces of a broadcast: finished ones on the disk between two programs, their writer and their reader (av/pieces, vstack#253) → its documentation in `av/pieces/src/lib.rs`
- web pages: Chromium as a source of picture and sound (av/web, a workspace of its own in av/web/chromium, vstack#198) → `.claude/rules/web-pages.md` (auto-loads on its `paths:`)
- NDI streams of programs on Windows (av/stream, vstack#223) → `.claude/rules/ndi-stream.md` (auto-loads on its `paths:`)
- NDI sources into a program that draws on a card (av/stream-in, crate `ndi-in`, vstack#233) → `.claude/rules/ndi-in.md` (auto-loads on its `paths:`)
- NDI outputs: ports, black, sound, the library's trial (av/output, vstack#200) → `.claude/rules/ndi-output.md` (auto-loads on its `paths:`)
- NDI SDK FFI (av-ndi) → `.claude/rules/av-ndi.md` (auto-loads on its `paths:`)
- vdisplay service (NDI → HDMI + ALSA) → `.claude/rules/vdisplay.md` (auto-loads on its `paths:`)
- vcapture: the camera capture program and its probe tools (vstack#72, was camera-box's cambox) → `.claude/rules/vcapture.md` (auto-loads on its `paths:`)
