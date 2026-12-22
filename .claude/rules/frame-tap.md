---
paths:
  - "av/tap/**"
  - "vcapture/src/frame_tap_feed.rs"
  - "vcapture/tests/it/frame_tap_114.rs"
---

# The frame tap (vstack#114): the grabber's newest frames for another process on the box

- **Contract:** vstack#114 and the crate doc of `frame-tap` (`av/tap/src/lib.rs`). The reader is autofocus
  (zbynekdrlik/autofocus), which pins a vstack tag; the box's vcapture must speak the same
  `layout::VERSION`. Bump it when a field moves or changes its meaning; `the_layout_of_version_1` pins it.
- **Nothing a reader does may reach the capture thread.** `Publisher::offer` takes no lock, allocates
  nothing (`tests/no_alloc.rs`) and makes one system call, a write to an eventfd only vcapture holds.
  Accepting, refusing, waking a reader and noticing a dead one is the `frame-tap` thread's work (off the
  capture core, `bind_with`). Keep new features on that thread.
- **Never hand a reader a descriptor the publisher reads or writes.** O_NONBLOCK belongs to the open file
  description, which `SCM_RIGHTS` shares: a reader that cleared it on a shared eventfd and filled the
  counter held the capture thread for good (review of vstack#114, `a_reader_cannot_make_an_offer_wait`).
  So the wake-up is a one-byte message with `MSG_DONTWAIT`, and the memfd is all a reader gets.
- **The journal has a budget** (`log_budget.rs`): a reader that reconnects in a loop would else write a line
  each time, and the capture thread logs through the same stdout lock.
- **The seals are the safety, not the reader crate:** without `F_SEAL_SHRINK` a reader's `ftruncate`
  kills vcapture with SIGBUS. `F_SEAL_FUTURE_WRITE` goes on after the publisher mapped the file.
- **Generations:** frame `seq` is in slot `(seq - 1) % 3`; its generation is 0 while it is written, then `seq`.
  Store 0, release fence, data, release store; the reader checks after its copy behind an acquire
  fence. The reader gets copies only (`copy_rect`), never a slice into memory that changes.
- **Which frames:** the emitted ones JPEG XS does not take (`frame_tap_feed::takes`, the odd 60 fps slots).
  With a 25/30 fps camera each tap frame can be the second copy of its picture, so `repeat` is always
  true: a reader compares `content_hash` with the last frame it used.
- **Access:** `/run/vcapture/frames.sock`, root:video 0660, the group of `/dev/video*`. A left socket is
  replaced at the start (the watchdogs leave by `process::exit`, without Drop).
- **On a box:** `frame-tap-read` (release asset `vcapture-probe-tools`) prints rate, age and copy time; it takes
  the one reader's place, so not while autofocus runs. video.json `frame_tap` and the journal's
  `frame tap:` line (only with a reader) carry the capture thread's copy time.
  `cargo run --release -p frame-tap --example tap_cost` measures the copy without a grabber.
