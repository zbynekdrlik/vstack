---
paths:
  - "av/compute/**"
  - "scripts/card-compute-validated.sh"
  - "av/encode/tests/card/computed.rs"
---

# Card compute (vstack#194): compute work on the graphics card

How to use it is in the crate's documentation (`av/compute/src/lib.rs`). Here is what the code does not
show.

- **The tests need a Vulkan that computes on the processor** (lavapipe, Ubuntu's
  `mesa-vulkan-drivers`; dev1 has it) and fail without one. Leave `VK_DRIVER_FILES` unset: with the
  environment of `.claude/rules/card-share.md` only the NVIDIA card answers.
- **Green tests say nothing about barriers, layouts and features.** With `Job::barrier` or `Job::renew`
  doing nothing, or `synchronization2` not turned on, all of them still pass on lavapipe (tried
  29.12.2026). The validation layer names each of these. After a change run
  `scripts/card-compute-validated.sh`; CI does too. The missing `shaderStorageImageExtendedFormats` was
  the one thing that neither noticed.
- **CI's layer (Ubuntu 24.04's 1.3.275) misses a barrier between two shaders** that work on the same
  buffer; it does see one between a shader and a copy. 1.4.357 sees both (tried 29.12.2026). So after a
  change of `Job`, `Pass` or a test with two passes, run the script by hand with 1.4.357 too: unpacked as
  `.claude/rules/card-encode.md` says, the script takes it from `VK_LAYER_PATH` and `LD_LIBRARY_PATH`.
- **The layer of Ubuntu 24.04 also does not follow a timeline semaphore that the processor waits
  for:** a second job on the same images is a `SYNC-HAZARD-WRITE-AFTER-WRITE` to it. That is why
  `common::run` in the tests also calls `device_wait_idle`. A new test that hands in two jobs either
  does the same or is judged by 1.4.357.
- **The script wants to hear of exactly two faults,** which two tests make on purpose. One of them is a
  missing barrier: a layer that does not look for hazards would otherwise pass everything.
- **A test must not end while a thread still closes a card:** 5 of 150 runs crashed in the driver at the
  end of the process (29.12.2026). Wait until `Arc::strong_count` of the card is 1.
- **Lavapipe accepts unknown feature structures without a word,** so a test for "the card refuses" has to
  ask for a feature it knows and lacks (`tests/it/open.rs` does).
- **On a real card** (by hand, CI has none): `cargo nextest run -p card-encode --features vulkan --test card
  computed`, with the environment of `.claude/rules/card-encode.md`. A shader draws `R8` and `RG8` on a
  family that only computes, and the encoder takes them where they lie. dev1, 29.12.2026: 56.8 dB at worst.
- **vswitcher's `vs-gpu` is where it came from.** Until vswitcher takes this crate, a fault found in one of
  the two goes to the other as well.
