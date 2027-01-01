---
paths:
  - "av/spout/**"
  - "av/spout-in/**"
  - "av/spout-names/**"
---

# Spout (vstack#220, #223): pictures for other programs on the same Windows computer, and from them

`av/spout` (crate `spout-out`) sends, `av/spout-in` receives, and what both know of Spout's shared memory is
in `av/spout-names`. What they do and which rules they keep is in the documentation of each crate, how the
library is renewed in `av/spout/vendor/spout2/README.md`. Here is what the code does not show.

- **Only the job `Spout on Windows` builds the C++ and runs `src/win`** of both, on the software card of Windows. The
  tests write into the list of senders of the whole computer and refuse to run where any program sends:
  never on a computer in use.
- **The lint of the Windows code runs on Linux too**, because the manifest has `links`: cargo then takes what
  `--config` says in the place of the build script, and no C++ is built. First `unset RUSTUP_TOOLCHAIN`, only
  the usual toolchain has that target:

  ```bash
  cargo clippy -p spout-names -p spout-out -p spout-in --all-targets --target x86_64-pc-windows-gnu \
    --config 'target.x86_64-pc-windows-gnu.spout_out.rustc-link-lib=["d3d11"]' -- -D warnings
  ```

- **`windows` is part of the interface** (`Sender::on`, `Sender::send_texture`): a program that gives its own
  device has to use the same version of it, so raising it is a change for wall-songs and songplayer.
- **wgpu is part of the interface of `spout-in`** and of `av/layers`, 31 as in wall-songs, wall-bridge and
  vswitcher. Raising it is agreed on vstack#223 or its successor first, all of them move together.
- **Every opening of a shared texture can cost its size in the card's memory for good** (wall-bridge#34). So the
  receiver opens one only when the handle is another one, and a refused one more and more seldom.
- **A name with an entry is taken, also when the list does not have it.** That needs receivers which do not keep
  the entry of a dead sender open. The library's do not (`getSharedInfo`), and Resolume did not on 9.10.2026:
  songplayer was killed while Arena showed it, and had its name back at the next start (songplayer#223).
- **Tried against Resolume only as songplayer's sender** (the LED wall, songplayer#223, #243, #251). wall-songs
  tries this one with the wall's Arena (wall-songs#112).
