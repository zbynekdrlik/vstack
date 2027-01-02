---
paths:
  - "av/recording/**"
---

# Recording file (vstack#196, #252): Matroska, the thread of the disk, and the room on it

How to use it is in the crate's documentation (`av/recording/src/lib.rs`). Here is what the code does not
show.

- **`oxideav-mkv` is pinned to one version on purpose.** Before a new one: diff its `src/mux.rs`, `avc.rs`
  and `aac.rs` against the old one (`https://static.crates.io/crates/oxideav-mkv/oxideav-mkv-<v>.crate`),
  read what changed, and run the tests. 0.0.13 (what vswitcher records with) and 0.0.15 have the
  same `mux.rs`, byte for byte. Its `oxideav-core` should be the one of streamer's `oxideav-aac`, or the
  application builds two.
- **No type of `jiff` or `oxideav` in the interface:** vswitcher has `jiff` 1, streamer 0.2.
- **Times are cut to whole ms on purpose.** vswitcher's lists of cuts give a picture the time
  `picture * 1000 / 30` in whole ms, and ffmpeg takes a part by them. With the nearest ms in the file it
  takes one picture too many in one of three parts.
- **ffmpeg's noise in AAC (PNS) is another one at each decoding.** A test that compares decoded sound sample
  by sample has to encode with `-aac_pns 0`.
- **`Cleaner` deletes files of people, so its rules about what stays only get stricter** (vstack#252). It comes
  from vswitcher (vswitcher#97), where it has run on both strihs since 29.12.2026 below 60 GB, as the owner
  asked: no more than is needed, also during a recording, and after each file a look whether the room really came.
  Whether somebody has a file open it knows by a lease of the kernel, which wants the owner of the file and a file
  system that has leases (ext4, xfs, tmpfs). Where it has none the file stays and `Told::stays` says so.
- **With the real encoder** (by hand, CI has no card): 29.12.2026 on dev1, three seconds each of H.264
  Constrained Baseline, High (1080p and 2160p) and High 4:4:4, H.265 Main (2160p) and Main 4:4:4 from
  `card-encode` into files; ffmpeg decodes from each file the same pictures as from the bare stream.
