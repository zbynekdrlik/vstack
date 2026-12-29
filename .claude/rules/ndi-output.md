---
paths:
  - "av/output/**"
---

# ndi-output (av/output): the outputs of a program over NDI (vstack#200)

- From vswitcher `e02dfcd` (`vs-media`'s `ndi.rs` and `ndi/`). **`Outputs` has all outputs of a process, not one**: NDI gives out its ports by itself and receivers go back to the port they remember, so the outputs have to know of each other (`ports.rs`). A program with one output gives `follow` a map with one. `order` names the ids that have a port of their own, from 5961 on. No other NDI sender may be in that process.
- The application calls `follow` and `report` again and again (vswitcher each second or with a change). A thread that broke begins anew only in `follow`. `How::Still` is the only thing the crate cannot mend itself: a program that has nothing but its outputs ends then, and what is around it starts it again.
- `Source` is the seam to the application: `pictures(show)` lives only while somebody takes the output, `sound(show)` is asked with every picture while there is none. When the sound of a slot is there is `Sound::due_ns`; a delay between picture and sound belongs in there, not into this crate.
- **NV12 and UYVY go to the library as they are** (`av_ndi::ndi::SentPicture`); both libraries take both. A new form goes into `PictureForm`, with its black in `output.rs` and its rows in the stand-in's `fake_send_video` (`ndi_gate_tests.rs`).
- **The library**: `Ndi::open` is nstack with the closed one in its place until the first output was in the network; `Ndi::only_nstack` has nothing in its place (`End::Outputs`: one that ended the program is tried again 60 s after the start). Each first thing that nstack does is on trial under the mark for 3 s. So a program that ends by itself calls `Outputs::end` and lets go of its `Ndi` before it leaves `main`, never `process::exit` before that; one with a SIGTERM handler of its own calls `start_mark::take_back()` (see av-ndi.md).
- Tests: `tests/it/network.rs` is NDI and the application, both pretended, with a switch for each trouble; `bench.rs` is a program that wants and asks every 10 ms. The tests in `library.rs` start this same test as a process (`NDI_OUTPUT_FOLDER`), with two libraries made by `cc`; give `rig` the test's own full name. The slowest four stay out of the mutation profile (`.config/nextest.toml`).
- **The real library**: `NSTACK_DIR=<folder with libnstack.so> cargo run --release -p ndi-output --example ndi_output -- [secs] [nstack|sdk] [nstack|sdk]` sends NV12 with sound and receives it again: times, black, missing sound. dev1 has the closed library in `/usr/lib/ndi`; nstack's file is in its releases (private repo, `gh api repos/zbynekdrlik/nstack/releases/latest`). Look for `left out` in nstack's lines too: that is how black that was a little too slow was found.
