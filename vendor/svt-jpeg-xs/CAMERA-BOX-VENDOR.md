# SVT-JPEG-XS in camera-box (issue 1387)

- **Upstream:** https://github.com/OpenVisualCloud/SVT-JPEG-XS
- **Pinned commit:** `01bc7cc7123d2e4a3e330632fabec873f3cee62b` (master, 28.10.2026; library and
  API version 0.10.0). The only release tag, v0.9.0 (20.6.2024), has an older ABI. This commit is
  the tree every issue-1387 measurement was built from (encode cost 6489131141, JPEG XS vs NDI
  6489509200, the N100 slice latency 6489539657).
- **Licence:** BSD-2-Clause-Patent (`LICENSE.md`).
- **Imported:** `CMakeLists.txt`, `LICENSE.md`, `Source/API`, `Source/Lib`, `third_party/cpuinfo`,
  verbatim. Not imported: the apps (`Source/App`), tests, googletest, docs, the ffmpeg/MTL plugins
  and the `Build`/`Bin` dirs. The top `CMakeLists.txt` reaches them only behind `BUILD_APPS`,
  `BUILD_TESTING` and `JPEGXS_PGO`, all forced OFF by `jxs/sys/csrc/CMakeLists.txt`.
- **Local patch: realtime policy** (issue 1387, live 31.10.2026): `Source/Lib/Common/Codec/Threads/SvtThreads.c`
  `svt_jxs_create_thread` no longer calls `pthread_setschedparam(..., SCHED_FIFO, 99)` when the
  process runs as root. camera-box runs as root, so upstream's block put the encoder workers ABOVE
  the capture thread (SCHED_FIFO 90) on the encoder cores; a worker now keeps its creator's
  scheduling (SCHED_OTHER, or the opt-in `CAMERA_BOX_JXS_FIFO_PRIO`). Pinned by
  `tests/it/jxs_wiring_1387.rs` `the_vendored_codec_never_raises_its_workers_to_a_realtime_policy`.
  Re-apply it after every update (step 1 below copies upstream verbatim).
- **Thread names** (vstack#30, 21.11.2026): `SvtThreads.c` / `SvtThreads.h`. On Linux,
  `SVT_CREATE_THREAD` passes its stage function's name to `svt_jxs_create_named_thread`, and every
  library thread names itself after it: `jxe-init`, `jxe-dwt`, `jxe-pack`, `jxe-final` (encoder),
  `jxd-init`, `jxd-work`, `jxd-final` (decoder), else `jxs-worker`. Unnamed, the threads read as
  their process (`obs`) on strih-snv, and a start-up stall could not be placed. Pinned by
  `jxs/sys/tests/thread_names.rs`. Re-apply it after every update.
- **Thread record** (vstack#35, 29.11.2026): `SvtThreads.c` / `SvtThreads.h`. On Linux,
  `svt_jxs_thread_record_begin` / `_end` collect the `pthread_t` of every library thread the
  CALLING thread creates in between (thread-local). The shim wraps `svt_jpeg_xs_encoder_init` with
  them and keeps each thread's CPU clock id, so the sender reads the encoder pool's CPU time with
  `clock_gettime`, never from /proc. Pinned by `jxs/sys/tests/pool_cpu.rs`. Re-apply it after
  every update. Declare anything that needs `pthread_t` AFTER the header's `_GNU_SOURCE`
  `#include <pthread.h>`: an earlier include hides `pthread_setname_np`, which CI's GCC 14 rejects
  (GCC 13 only warns). Check with `CFLAGS=-Werror=implicit-function-declaration cargo build -p
  svt-jpegxs-sys` after `cargo clean -p svt-jpegxs-sys`.
- **Thread stacks** (vstack#97, 19.12.2026): `SvtThreads.c` `svt_jxs_create_named_thread` gives every
  library thread a 1 MiB stack. Upstream only raises a smaller default to 1 MiB, so on Linux each
  thread got 8 MiB. vcapture locks its memory (`mlockall(MCL_FUTURE)`), and the kernel then fills
  each new stack at once: 32 MiB per encoder open, 10-14 ms on dev1 and 50-120 ms on the PP
  cameras. The codec's largest stack frame is 4 KiB (19.12.2026, the debug library). Pinned by
  `jxs/sys/tests/thread_stacks.rs`. Re-apply it after every update.
- **Built by** `jxs/sys/build.rs`: static, Release, no LTO, no `-march=native`, outputs in cargo's
  `OUT_DIR` (never in this tree). Needs cmake >= 3.10, a C compiler and nasm >= 2.14 (`ASM_NASM`
  names one that is not on PATH).

## Updating

1. Copy the same five paths from the new upstream commit over these, verbatim, then re-apply the
   local patch above (the pinned test fails until it is back).
2. Update the commit here and in `vendor/README.md`.
3. Run `cargo nextest run -p svt-jpegxs-sys` and
   `cargo nextest run -p vcapture --features jxs --test it jxs_loopback_1387::`.
   An API change shows up in `jxs/sys/csrc/jxs_shim.c`, which includes the real headers; the
   Rust side declares no SVT struct.
4. Re-measure on a cambox (`.claude/rules/jxs-link.md`, live acceptance) before the fleet runs it.
