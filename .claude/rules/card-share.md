---
paths:
  - "av/share/**"
---

# Card share (vstack#131): pictures on the graphics card for other programs

The rules for writers and readers are in the crate's documentation (`av/share/src/lib.rs`,
`src/vulkan/mod.rs`). Here is what the code does not show.

- **The card's tests run by hand, CI has no card.** On dev1 (RTX 2070 SUPER, 580.178.04; the driver's
  Vulkan part is unpacked in `~/nvgl`, not installed):

  ```bash
  export VK_DRIVER_FILES=$HOME/nvgl/icd_egl.json LD_LIBRARY_PATH=$HOME/nvgl/usr/lib/x86_64-linux-gnu
  cargo nextest run -j 2 -p card-share --features vulkan --test card
  cargo run --release -p card-share --features vulkan --example card_share_latency -- 15 card   # or cpu
  ```

  Run the tests before a release that changes `src/vulkan/`. They fail without a card and never skip.
- **The target `card` has `test = false`** because CI runs `--all-features` (coverage, mutants, clippy).
  So nothing builds or lints it unless it is named: after a change of the API also run
  `cargo clippy -p card-share --features vulkan --test card -- -D warnings`.
- **Raise `LAYOUT` (`src/vulkan/layout.rs`)** when anything of the image changes (usage, tiling,
  planes), not only the bytes: both programs create the image themselves, and an import over a
  different one is undefined, not an error. Raise `VERSION` (`header.rs`) for the header and the answer.
- **No validation layer has seen this code** (none on dev1, 22.12.2026), and this driver forgives:
  with every barrier removed all tests still pass. A green run says nothing of layouts and queue
  families; read them against the table in `src/vulkan/mod.rs`, and run the layers where they are.
- **What the driver does with work that never ends** (580.178.04): a killed writer's socket closes
  within milliseconds, but its process stays some 5 s while its work is blocked. A program that ends
  by itself with blocked work of its own never leaves (its exit waits for the card).
- **Every member of the socket's group is trusted** (decided 22.12.2026, vstack#131): a reader holds
  the card's memory and semaphore and can write and signal both; no seal exists for them. What holds
  nevertheless: a reader that is slow, stopped, killed or silent costs only its own connection.
- **OPAQUE_FD only.** `/dev/dri/renderD128` refuses the account on dev1, so DMA-BUF (Chromium's
  pictures) could not be tried there.
- **A reader has at least `slots - 1` steps of the writer**, 33 ms with 3 slots at 60 a second. A reader
  that is refused often needs more slots, not another check.
- **A program that writes must not fork without `exec`:** the child inherits the lock on the name
  (`crew.lock`), and the next writer gets `NameTaken` until that child ends.
