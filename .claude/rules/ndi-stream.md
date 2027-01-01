---
paths:
  - "av/stream/**"
---

# NDI streams of programs on Windows (av/stream, crate `ndi-stream`, vstack#223)

What it does and how to use it is in the crate's documentation (`av/stream/src/lib.rs`). Here is what the code
does not show.

- **It is on the air on songs-snv** (wall-songs since December 2026, as `ws-ndi`), and wall-bridge is to send
  the LED wall with it. The boxes with Linux (vdisplay, vcapture, vswitcher, streamer) use `av-ndi` and `ndi-output`,
  which know the cameras' forms and the genlock grid. A change in how NDI itself behaves has to reach both.
- **`grafton-ndi` is part of the interface**: `start` gives its `Ndi` to what wall-songs keeps at home (`route`,
  `sight`, `pulse`). Raising its version is a change for wall-songs.
- **The lock file keeps its name, `wall-songs-ndi.lock`.** Every program that makes a source on that computer waits
  there for its turn, older versions of wall-songs too, and one with another name would take a port that is meant
  for somebody else. It is in the folder for temporary files, so on Windows only programs of the same user meet
  there.
- **Ports 5961 to 6060**: nstack gives out these, and when all are taken any other, another one each time (its
  `ports.rs`). A port above would make `Apart` hold all of them, so such a wish is an error.
- **`Stream::open` takes the turn itself.** A program that holds `ports::turn()` or an `Apart` while it opens a
  stream waits two seconds for itself, and then goes on without the turn.
- **The tests need no NDI**: `stand-in` is a library with the functions that `grafton-ndi` demands, and
  tells what it was asked for. A new function that the crate calls has to work there. `ndi-in` tests its
  receiving with it too (`src/receive.rs`). The job `Spout on Windows`
  runs them on Windows too. The lint for Windows runs on Linux, with the usual toolchain:
  `cargo clippy -p ndi-stream --all-targets --target x86_64-pc-windows-gnu -- -D warnings`.
- **With a real library**, here with nstack and with the closed one (1.1.2027, both on port 5990, 2580 x 360 at 60
  received whole on the same computer):
  `cargo run --release -p ndi-stream --example send -- SECONDS NAME PORT /WHOLE/PATH`, and beside it
  `cargo run --release -p av-ndi --example ndi_intervals -- NAME`. Give each trial its own name: two of one name
  are not told apart.
