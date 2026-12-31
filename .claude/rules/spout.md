---
paths:
  - "av/spout/**"
---

# Spout sender (av/spout, crate `spout-out`, vstack#220): pictures for other programs on the same Windows computer

What it does and which rules it keeps is in the crate's documentation (`av/spout/src/lib.rs`), how the
library is renewed in `av/spout/vendor/spout2/README.md`. Here is what the code does not show.

- **Only the job `Spout on Windows` builds the C++ and runs `src/win`**, on the software card of Windows. The
  tests write into the list of senders of the whole computer and refuse to run where any program sends:
  never on a computer in use.
- **The lint of the Windows code runs on Linux too**, because the manifest has `links`: cargo then takes what
  `--config` says in the place of the build script, and no C++ is built. First `unset RUSTUP_TOOLCHAIN`, only
  the usual toolchain has that target:

  ```bash
  cargo clippy -p spout-out --all-targets --target x86_64-pc-windows-gnu \
    --config 'target.x86_64-pc-windows-gnu.spout_out.rustc-link-lib=["d3d11"]' -- -D warnings
  ```

- **`windows` is part of the interface** (`Sender::on`, `Sender::send_texture`): a program that gives its own
  device has to use the same version of it, so raising it is a change for wall-songs and songplayer.
- **Where the list cannot be read, the entry decides whether a name is taken; where it can, only the list.** An
  entry without a place in the list may be that of a dead sender which a receiver still has open. If Resolume
  does that is not known, and refusing such a name would keep a sender away until Resolume ends.
- **Tried against Resolume only as songplayer's sender** (the LED wall, songplayer#223, #243, #251). wall-songs
  tries this one with the wall's Arena (wall-songs#112).
