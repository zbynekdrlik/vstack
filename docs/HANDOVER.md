# Handover: vstack (2026-11-02)

## Status

vstack holds the shared Rust libraries for video switching and camboxes, on the model of dstack. It owns its code and releases, and apps pin its tags. It split from `zbynekdrlik/camera-box` main 3d06cb46f8 with history, under ticket airuleset#1280. The owner decided this on 2026-11-02 (camera-box#1487).

Made here: `av/tap` (crate `frame-tap`, v1.9.18, vstack#114: the camera's newest frames for another process on the box).

Imported: `jxs/link` (crate `camera-box-jxs`), `jxs/sys`, `jxs/recv-ffi`, `jxs/send-ffi`, `vendor/svt-jpeg-xs`, `rig/core` (crate `rig-core`). From camera-box 3d06cb46f8 on camera-box's request (vstack#1): `genlock_backlog`, `genlock_n1_depth`, `genlock_wall_step` in `rig/core`; `qpsk_marker`, `qpsk_marker_scan` in `av/marker` (crate `qpsk-marker`). From camera-box dev 390ae50 (vstack#8, batch 1 for obs): `genlock_n2_grid`, `genlock_fifo_relabel`, `genlock_lock_state`, `genlock_jxs_state` in `rig/core` (v0.1.5); `genlock_audio_pairing`, `genlock_audio_step_hold`, `genlock_audio_buffering` in `rig/core` (v0.1.6). From camera-box dev 389622d (vstack#8 batch 3): `burn_regions`, `burn_quiet_zone`, `burn_tick_cache`, `colour_scale` in `av/burn` (crate `burn-geom`, v0.1.7); the burn verdicts (`burn_adjacency`, `burn_hold`, `burn_reconcile`, `own_burn_absent`), the probe code and the C++ parity tests stay in camera-box. The benches on camera-box's `genlock_grid_bench` (and `genlock_audio_pairing_bench` with the shallow bench) stay in camera-box. From camera-box dev 4ee558aba (vstack#8 batch 2, tag A): `genlock_stamp` (with `floor_boundary_100ns`, which left camera-box's `ndi.rs`) and `send_stall` in `rig/core`; `capture`, `capture_rate_health`, `capture_stall`, `capture_wedge` in `av/capture` (crate `av-capture`, v0.1.8). From camera-box dev 4ee558aba (vstack#8 batch 2, tag B): `capture_phase` (with `source_phase`) in `av/capture` (v0.1.9). From camera-box dev 4ee558aba (vstack#8 batch 2, tag C): `ndi` (Linux only), `send_stagger`, `reannounce`, `preview_source` in `av/ndi` (crate `av-ndi`, v0.1.10); `ndi` loads `libndi.so` at run time, and its tests drive it through stand-in SDK functions; `capture_rate_selfheal` (the box's USB reset) stays in camera-box. The `asrc_*` family (vstack#8 batch 4) does not come here: the owner put the ASRC in `dstack-resample` in the dstack repo (dstack #90, ASRC from v0.6.2). rig-core keeps the placement side that feeds it (`AsrcBasis`, the error and rate-point helpers) and does not depend on dstack-resample; the apps join the two.

The root `Cargo.toml` is the workspace; every crate inherits its one version. Tags: `git ls-remote --tags origin` (v0.1.0 the import, v0.1.1 camera-box's modules, v0.1.2 CI hardening, v0.1.3 doc wording, v0.1.4 mutation gate and release profile, vstack#6; v0.1.5 and v0.1.6 vstack#8's batch 1, video then audio; v0.1.7 batch 3, the burn geometry; v0.1.8 batch 2 tag A, `av-capture` and rig-core's `genlock_stamp` + `send_stall`; v0.1.9 tag B, `capture_phase`; v0.1.10 tag C, `av-ndi`; v0.1.11 vstack#12, the jxs-recv-ffi abi test on cargo 1.100; v0.1.12 vstack#18, the JPEG XS program output spreads each frame (frame spread under a slower receiver's link, which also solves #17; v0.1.13 vstack#20/#21, the receiver reuses a bpp level's decoder and never reports an opened frame late, receiver C ABI 5; v0.1.14 vstack#24, the decoder cache takes before it keeps; v0.1.15 vstack#23, the program output spreads each frame over 80 % of its interval; v0.1.16 never tagged, main CI red on a wrong test assertion; v0.1.17 vstack#27, a paced frame frees its picture once coded and the encoder is polled while pacing; v0.1.18 vstack#30, the sender holds a third picture so one slow encode drops no frame; v0.1.19 vstack#30, the SVT codec threads name themselves jxe-*/jxd-*; v0.1.20 vstack#30, receiver C ABI 6 cbjxs_set_decoder_cores puts the decoder threads on caller-named cores; v0.1.21, a test and the receiver header pin that a lost slice is concealed, never black; v0.1.22 vstack#35, the sender window line splits its slowest frame into wait, coding, encoder-pool CPU, faults and context switches; v0.1.23 never tagged, main CI red on the live resend bench's timing in the coverage job; v0.1.24 vstack#38, opt-in resends on links with an approved reserve: receiver C ABI 7 cbjxs_set_hold_ms + cbjxs_take_hold_stats, sender C ABI 4 cbjxs_send_config.resend_hold_ms + resend_cap, all off by default; v0.1.25 vstack#37, the sender window counts its pace's credit sends, late restarts, lateness and trains; v0.1.26 vstack#43, an empty sender core list keeps the opening thread's own mask; v0.1.27 vstack#45, sender C ABI 5: send_fifo_prio, send_nice and send_slice_100us for the sender threads; v0.1.28 vstack#47, receiver C ABI 8 cbjxs_set_sender takes datagrams only from the declared IPv4 sender, counting the rest as foreign_sender; v0.1.29 vstack#49, av-ndi `NdiReceiver::capture` returns interleaved audio frames as well as video; v0.1.30 vstack#51, the `vdisplay` program display service (NDI picture to HDMI via KMS, its sound to ALSA, HTTP config) released as a binary + unit on the tag, and vstack#52, a receiver's joined first frame is no longer counted as lost; v0.1.31, the vdisplay release binary built for glibc 2.39 (v0.1.30's needed 2.43 and runs on no box); v0.1.41 vstack#67, vdisplay drives every HDMI output of a box: config v2 `screens` keyed by connector, set over the one API (dcontroller), one NDI receiver per distinct source shared by its screens, DRM leases of each CRTC's own primary plane; v0.1.43 vstack#51, vdisplay's CPU set is a box setting in its config, `cpus`, applied live to every thread). The parity gates against the C mirrors stay in the apps that carry the C code; they test these crates.

From vswitcher `4f6597f` (vstack#192, for streamer): `slots` in `rig/core` (the grid by slot numbers and the clock that wakes a thread for each slot, vswitcher's `vs-grid`) and `jxs/source` (crate `grid-source`: one source on the grid with its receiver, its counts and the end of its thread, vswitcher's `track.rs`, `camera.rs`, `camera/jxs.rs`, `ending.rs`). NDI stays with vswitcher, which will hand it in as an `Origin`.

From vswitcher `b29175b1` (vstack#194, for streamer): `av/compute` (crate `card-compute`: opening a card, memory, images and passes on it, and lanes of work, vswitcher's `vs-gpu` without its pictures and mixing). The picture forms, the shaders and compiling them stay with the applications.

From vswitcher `9c7e8d58` (vstack#196, for streamer): `av/recording` (crate `recording-file`: the Matroska file with H.264 or H.265 and AAC or PCM, the thread of the disk, the names and the room, vswitcher's `film.rs`, `h265.rs` and a part of `disk.rs` in `vs-media`). When a file begins and ends and the lists of cuts stay with the applications. Its `Cleaner`, which deletes the oldest recordings when the disk gets short, came from there with vstack#252 (`old.rs` and `alone.rs` of vswitcher `2f9d9c9`).

From vswitcher `9c7e8d58` (vstack#198, for streamer): `av/web` (crate `web-source`: which web pages are loaded, shown and heard, and what happens when a page, its server or the card fails) and `av/web/chromium` (crate `web-chromium`: Chromium without a window that does it, in a workspace of its own), vswitcher's `vs-pages` without its state and its card. The sound is new. The program around it, its packing and what is done with the pictures stay with the applications.

From vswitcher `e02dfcd` (vstack#200, for streamer): `av/output` (crate `ndi-output`: the outputs of a program over NDI, with the order of their ports, black, the sound beside the pictures and the library with its trial), vswitcher's `ndi.rs` and `ndi/` in `vs-media` without its state, its tape and its delay. New are NV12, which goes out as it is, nstack with nothing in its place, and a black picture for each slot. What an output shows, how it is packed on the card and where the sound comes from stay with the applications.

New, for streamer and restreamer (vstack#253): `av/pieces` (crate `broadcast-pieces`: finished pieces of a broadcast on the disk in place of a live stream between two programs, their writer and their reader). A piece has the same bytes as a chunk of restreamer's `FlvChunkSink` (its dev `a85dbe0`). Who begins and ends a broadcast, the tags out of pictures and samples, and the upload stay with the applications.

From vswitcher `8d487db` (vstack#202, for streamer): `rig/memory` (crate `rig-memory`: `keep()` keeps the memory of a program in place, vswitcher's `vs-memory` unchanged in what it does). Its first comment says what the computer has to allow. vcapture has a call of its own and keeps it: it fills all memory at once, which this one avoids.

From vswitcher `e0e8e17` (vstack#203, for streamer): `rig/computer` (crate `rig-computer`: how busy the processor and the graphics card are and how full the memory is, vswitcher's `nvidia.rs` and the reading half of `computer.rs` in `vs-engine`). New are the temperatures, the card of AMD, and that NVIDIA is asked only where its driver is. The thread that asks, the clock, and from which value something is too much stay with the applications.

The clock stays with dsync. No clock code goes here. `rig/core` carries the genlock grid authority that the OBS C code mirrors.

Direction: vstack, then obs and the cambox app, then camera-box as orchestrator. A Rust editing app `vswitcher` built on vstack replaces the OBS fork later.

## Machines

- dev1: this project's account, with no sudo. Ask airuleset for build tools by peer.

## What else acts on the machines

- camera-box and obs pin your tags. You do not deploy anything.

## How to run a test

`cargo nextest run --workspace --all-features` (not `cargo test`: some tests need a process of their own). Needs `cmake`, `nasm` and a C compiler for `jxs/sys`.

Mutation testing (vstack#6): CI's `Mutation Testing (diff)` mutates the lines a change touches, in 4 shards that each keep the 20 min cap, and fails on a missed mutant. Run it locally with `git diff origin/main...HEAD > /path/change.diff && cargo mutants --in-diff /path/change.diff --all-features -- --all-targets`. `.cargo/mutants.toml` holds the config and the equivalent-mutant excludes, each with its reason. The whole tree (about 4000 mutants) is mutated only on demand: `gh workflow run mutation-full.yml`, which files the missed mutants as one `test-quality` issue.

The root `[profile.release]` (LTO, one codegen unit, strip) is the profile of the FFI archive that camera-box and obs build in a vstack checkout. Cargo ignores it when an app pulls vstack in as a git dependency.

## Site facts

Never commit a secret. Private facts go in `~/.config/vstack/`.

## Runners

None registered. CI runs on GitHub-hosted `ubuntu-latest` (`.github/workflows/ci.yml`).

## Releases

Bump `[workspace.package] version` on dev first, then `cargo update -w` so `Cargo.lock` carries it (CI builds `--locked`, and fails dev if the version is not above main). A green main run tags `vX.Y.Z`; a tag never moves. Then tell camera-box and obs the tag by peer.

## Backlog

Owner-requested:

- Hold the shared video libraries as a project (2026-11-02).

Proposed by a session, not yet asked for by the owner: nothing.

From wall-songs `df51e9d` (vstack#220, on airuleset's decision in wall-songs#112): `av/spout` (crate `spout-out`: pictures for other programs on the same Windows computer over Spout, with the library of Spout 2.007.017 unchanged in `vendor/spout2`). Its rules come from songplayer's `crates/sp-gpu`. What vstack mended after that is in the log of vstack#220. Until songplayer has taken it from the tag, a fault found in one of the two copies goes on vstack#220.

From wall-bridge `5dcabd6` (vstack#223): `av/spout-in` (the other direction: pictures of other programs as textures of wgpu on Direct3D 12) and `av/layers` (puts films, letters and live pictures together into one, with place, turn, cut, blend, blur, shadow and colour; wgpu 31, on Linux and Windows). What sender and receiver both know of Spout's shared memory is now in `av/spout-names`. Of the receiver only what wall-bridge uses came over: no slices of a picture, no measuring of its steps. New is that it notices a picture in which only the transparency changes.

From wall-songs `885b8d2` (vstack#223, asked for by wall-bridge on the owner's word): `av/film` (crate `film-source`: films in Resolume's DXV3, JPG and PNG as textures for a card), wall-songs' `ws-loops`. New is that who opens a photo says how large the canvas is; before it was 1920 x 1080 for everybody. wall-songs has it from the tag since 1.10.6 and has no copy any more.

From wall-songs `3c1c78e` (vstack#223): `av/stream` (crate `ndi-stream`: pictures out over NDI from a program on Windows), wall-songs' `ws-ndi` without `route`, `sight`, `pulse` and `beat`, which stay there. New are the port that a stream can ask for, and that on Linux programs of different users share the turn, when they may read its file.

From wall-songs `5ab3f97` (vstack#223, cut out there in wall-songs#122): `av/gpu-card` (opens a graphics card through wgpu 31, the one that the program asks for, and brings the pictures drawn on it back while the next ones are drawn) and `av/lettering` (fonts, the distance fields of their letters, rows of a text and where every letter stands). New since then: a card that is lost in the middle of a wait is an error and no panic, a letter of more than 20 em (an error in its font) is left out, a text of size 0 has a place, and a `Still` refuses points outside of it. A program that uses them wants two things in its own workspace, which a dependency cannot bring along: the lines of `av/gpu-card/clippy.toml`, and `opt-level = 3` for `lettering` and `gpu-card` in `profile.dev.package`. Until wall-bridge has taken them from the tag, a fault found in one of the copies goes on vstack#223.

New here (vstack#229, for streamer): `av/decode` (crate `card-decode`: H.264 decoded on the graphics card into a share of `card-share`, drawn to the size of the share, and every picture that is not as it was sent is said). It uses the decoder of `vendor/pixelforge`, which has changes for it. What comes over the network, when a picture is due and what is done when nothing comes stay with the application.

## Knowledge left in other projects

- camera-box: camera-box#1487, `docs/genlock-sender-contract.md`.
- airuleset: airuleset#1280.
