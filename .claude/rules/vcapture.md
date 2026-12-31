---
paths:
  - "vcapture/**"
  - "av/preview/**"
---

# vcapture: the camera capture program and its measuring tools (vstack#72)

- **Named vcapture (owner 18.12.2026):** the crate dir `vcapture/`, the package and the binary
  `vcapture`, `vcapture --version`, the release assets `vcapture-linux-amd64.tar.gz` and
  `vcapture-probe-tools-linux-amd64.tar.gz` (with `vcapture-probe`, the probe-featured binary). The
  lib keeps its internal name `camera_box` (no one outside the crate sees it, and renaming it
  touched ~1000 lines for nothing). Kept on purpose: the `CAMERA_BOX_*` environment and
  `/etc/camera-box/config.toml` (camera-box's units and boxes set them), and the CI check names
  `... (cambox)` (the main ruleset requires them by name; renaming them needs the ruleset changed
  first). Imported with its history from camera-box@50571bddc2 (release v1.8.32) by
  `git filter-branch --index-filter` (crate paths only, moved under `cambox/`, renamed `vcapture/`
  in v1.9.7) and one merge commit. The import's second parent `e4191ff5fc` is the imported freeze
  tree. Features `probe` and `jxs`.
- **No in-program intercom (camera-box issue 1566, v1.9.7):** every camera runs
  intercom-cambox.service. The power button stays (`power_button.rs`: its double press cycles the
  cameraman preview, vstack#119; a single press is only logged). The cameras' config.toml still carry an
  `[intercom]` table: it loads, ignored (serde without `deny_unknown_fields`; keep it that way).
- `vcapture --version` prints `vcapture X.Y.Z+g<10 hex>`: the workspace version plus vstack's commit
  (`build.rs` runs `git rev-parse` in the checkout, else `GITHUB_SHA`, else `nogit`). The installers
  and rig gates read it; keep the format.
- Tests read files from camera-box that never enter vstack's history: `vendor/` (the OBS and
  DistroAV C of the 29 parity tests) and five rig scripts. `scripts/fetch-vcapture-vendor.sh` puts the
  freeze commit's copies into gitignored `vcapture/vendor/` and `vcapture/scripts/`; run it once before
  `cargo nextest run -p vcapture --all-features` (CI does). A new test that reads another
  camera-box file: add the path to the script's list and to `.gitignore`, or the test fails.
- The Test job also needs ffmpeg (`recording_decode`), libsimde-dev and libv4l-dev. CI installs the
  static ffmpeg by `scripts/install-ci-ffmpeg.sh`; locally the system ffmpeg works.
- One workspace links one `alsa-sys`: cambox uses `alsa` at vdisplay's cpal version (0.11). Moving
  vdisplay's cpal moves cambox's `alsa` with it.
- The capture program's gates are their own jobs: `Test (cambox)` (about 2900 tests, ~3 min on 16
  cores), `Code Coverage (cambox)` (47 % of `vcapture/src` lines, camera-box's floor and ignores; the
  workspace 93 % job excludes camera-box), `Build (cambox, ubuntu-22.04)` (glibc 2.35, the release
  tarballs) and the windows-2022 probe build. The release-tag waits for all four.
- Mutation: camera-box's `-e` / `--exclude-re` set is in `.cargo/mutants.toml`, anchored to
  `vcapture/src`. camera-box ran mutants only on demand, so cambox code that was never gated meets the
  diff gate the first time vstack edits it: expect to write tests for what an edit touches.
- `scripts/mutants-diff.sh` diffs `cambox/` against the imported freeze while the base lacks the
  import, so the import PR mutated only vstack's own edits; afterwards every diff is plain.
- This account cannot install `llvm-tools-preview` (the shared toolchain in /opt): coverage is
  measured on CI only.
- Not here: the box setup and systemd units (camera-box / mediabox), the rig tooling and its
  harness tests (dcontroller), the vendored OBS tree (obs). A release-blocking camera-box fix
  comes as a vstack issue.
- **Is it a camera that the card sees? (vstack#211)** In Spišská a splitter can feed cam2's own HDMI output to
  the cards of cam2, cam3 and cam5 (mediabox's test rig, also left so between services). Then `source_rate_ppm` in
  `/video.json` is the same on all three to 0.02 ppm; three cameras have three clocks. Such a picture can be black
  (16) with a good signal, so the word is `black`, not "no signal" (99 of 100 pixels at 0).
- **`GET :8896/api/status` (vstack#91, camera-box#1600):** dcontroller's rig-service contract v2 on
  the same std server as `/video.json` (`cambox_video_http::route` / `spawn_routes`, the body from
  `cambox_status::render_route`). `cambox_status::judge` is pure over one `CounterSnapshot` and reads
  only the NEWEST windows, timed on the counters' monotonic clock (`now_mono_ms`, `window_mono_ms`,
  `jxs_window_mono_ms`; 0 = the counters' creation before the capture loop): run totals and the
  once-set `jxs_connected_at_ms` would keep a sender that stops after a good hour `ok`, and a
  stepped wall clock would move the verdict (PR 92 review). bad = no 5-s window after
  `STATUS_GRACE_MS` (15 s), the newest window older than `WINDOW_STALE_MS` (15 s: the capture loop
  ends a window only when it gets frames), a black window (`luma_levels::is_black`), the rate below
  `RATE_WARN` (50 %), the camera's pictures outside 57-63 a second in every window for a minute
  (`camera_rate`, vstack#190: a camera at 50 negotiates 50, so the check against the negotiated rate
  passes it; the card's own picture without a signal is left out), the newest window captured frames
  and sent none to NDI; warn = starting, the
  rate below `RATE_OK` (95 %: a source clock 119 ppm slow is fine) or no negotiated rate, a JPEG XS
  link not up after the grace, its newest window stale (> 15 s, windows every 5 s) or with 0 frames,
  an unreadable `/etc/mediabox/machine.json`. Inside the grace a slow rate or a window that sent
  nothing to NDI only warns (the first window's clock starts before the device streams). `switchable: true` since vstack#134. The machine file is read per request; its parsing is the shared `rig-service` crate
  (vdisplay re-exports it as `vdisplay_config::rig`). Loss rates stay in `/video.json`.
- **The JPEG XS link in the status (vstack#98, contract v2 §1.6):** `/api/status` carries `links`,
  one `{id: "jxs", to: <target host>, kind: "jpeg-xs", direction: "up", health, problems, detail}`
  per sender. `detail` = `<bpp> bpp (cap <n>|auto|auto, <step-down reason>|fixed) · <fps> fps ·
  lost <n>/5 s` from the newest send window (`rx_slices_lost` / `rx_bpp_cap` come from the receiver's reports through
  `jxs_send::control`). Bad = no picture on the link (`judge_jxs`'s problems); warn = starting,
  reported loss, late frames, a frame the sender dropped (all counted in that window), or a
  receiver cap. A step down that loses nothing is
  `ok`, its reason in the detail (vstack#112, owner 18.12.2026). These warnings stay on the link, never on the
  node's health: a camera capped at 4 bpp is still a healthy camera. The status `app` is `vcapture`.
- **On/off, `PUT /api/state` (vstack#134):** `main.rs` starts devices, senders and threads only in
  `run_capture_loop`, once per on; each new thread there goes into `Started`, or an off leaks it.
  A part that does not end within 15 s exits 83, and systemd restarts into the saved state. After
  the first off tty1 stays in graphics mode (`rig_core::console`; text back: `vdisplay.md`).
- **`/api/config` on `:8896` (vstack#126):** where the JPEG XS picture goes, its resend reserve and
  its bpp ceiling (`camera_config`, `config_api`, `jxs_switch`). A saved
  `/var/lib/private/vcapture/config.json` wins over the drop-in's target, target name, resend hold and bpp
  ceiling for good, so changing those in the drop-in does nothing on a box that has one: read the
  status' `config_source` first. The rest (`_BPP` = a fixed quality, `_BPP_MIN`, `_PACE_MBPS`,
  `_DATAGRAM`, `_RESEND_CAP`, `_CORES`, `_FIFO_PRIO`) still comes from the drop-in. That
  directory is on the cameras' one partition that outlives a reboot, and the unit is
  `ProtectSystem=strict`: without camera-box's `ReadWritePaths` a PUT answers 500, and without its
  `After=cambox-state.service` a boot may miss the file (camera-box#1643). `resend_hold_ms`
  must equal the receiver's own reserve, so it changes with the strih. `monitor.start` is the picture of the
  operator's monitor after a start and after off and on (vstack#179; `camera_info`, layout 3, on cam5 and on all four in Poprad).
- **nstack, the one library for NDI** (vstack#154, alone since v2.3.0), at both ends: the camera's NDI (`ndi_library`
  in the status) and the operator's monitor (`ndi_monitor_library`), each an `NdiLibraryChoice::only_nstack` with a mark
  file of its own beside the config (`ndi-library-starts`, `ndi-monitor-library-starts`). The keys `ndi.library` and
  `ndi.monitor_library` are retired: read whatever they say, never written. Its file is not in the release:
  `NSTACK_DIR` or `/usr/lib/nstack`, and it must lie there BEFORE a camera gets v2.3.0. **A library that cannot be used costs
  the camera its NDI and nothing else**: the capture side and JPEG XS start and go on, the status says why (a camera that is
  to send NDI and sends none is `bad` after the grace, as before), and it is
  tried again (the sender every `TRY_AGAIN`, the monitor before each search). Once opened it stays in memory
  (`-z nodelete`): a file replaced at the same path counts after a restart of vcapture, and until then the old one keeps a
  read-only root writable (`mount point is busy`, cam3 and cam5, 24.12.2026).
  Why not the closed SDK: its sender ends vcapture (vstack#101) when a receiver goes while the greeting still runs (its thread
  `ndis:recv` throws `std::system_error`, which nothing of ours can catch).
  It starts under its mark and with a limit of 10 s, then `_exit(82)` (av-ndi's `start_mark.rs`). A vcapture that finds the
  mark leaves it alone until somebody switches the camera off and on (`ConfigApi::switched_off`), or for the sender's mark the
  NDI output; a
  capture side that ends by itself is no such switch. A limit that goes on inside the process does not hold: a
  library that hangs has av-ndi's lock `TURN` or the loader's. The limit is a system timer, not a thread: a new thread
  takes the loader's lock before it counts. A crash later, while it sends, restarts vcapture each time, up to the unit's
  `StartLimitBurst`. The monitor's mark stands once more for the first search, the first receiver and its first
  picture, 3 s each, without the limit; a source that is not found says nothing about the library. What ends the process
  for another reason takes the marks back (`start_mark::take_back`): a new exit in `main.rs` must do so too. `stop_stuck`
  does not, on purpose: a display thread that hangs in the library ends there. A trial that has not come back for 20 s
  keeps its mark in any case, and the log says so while vcapture runs (vstack#168, v2.0.2).
  The saved file has the `ndi` key only when the output is off, because versions before 1.9.43 refuse it and would lose
  the JPEG XS target. From 1.9.43 on the file is read by `CameraConfig::from_file` (`rig_service::take_unknown`), a PUT
  stays strict. The probe tools still use the SDK.
- **`ndi.output`** (vstack#173, v2.1.0): `false` = no NDI sender at all, for cameras whose picture goes over
  JPEG XS only. A picture without a receiver still cost three passes over it (the hand-off's copy,
  YUYV to UYVY, the copy nstack keeps for a newcomer): 2.5 ms on dev1 with nstack 0.4.0, 5.2 ms with
  the SDK. The `ndi-send` thread follows the setting between two frames (`ndi_output.rs`); without a
  sender the hand-off takes no frame. Doing nothing while `receivers()` is 0 instead would show a
  newcomer the last picture that the library was given, minutes or hours old. In burn mode the burn
  thread follows it too. The line `Streaming: N fps emitted / M fps captured` counts the emit gate, not NDI, so it
  proves a living camera either way; `/api/status` says `ndi_output: false`, `/video.json` has no `ndi`
  connection then.
- **`capture_lost` is not a picture loss (vstack#93, camera-box#1387):** it is the emit grid's
  repeats (`sent - captured` per window), so a source whose clock is slower than the grid raises it
  evenly with nothing lost. cam7's 28 an hour were first read as such a clock (119 ppm slow); its
  journal says otherwise (15.-16.12.2026): `src_ppm` +7, 126 `hidden_drops`, and their times wander
  7.5 slots off an even rate (two clocks stay within one), so the card really delivered nothing
  there. Check `src_ppm` and the spacing of the `hidden drop` lines before calling a steady loss a
  clock. The pictures the device never delivered are
  `capture_lost_pictures` = `capture_dropped` (V4L2 sequence gaps) + `capture_gap_pictures`
  (`av_capture::picture_gaps`: a slot line seeded from the negotiated rate and locked to the
  source; slots beyond the sequence step are missing pictures, counted only once `CONFIRM` (3)
  frames in a row show them and `HOLD` (64) frames passed without a rate change; a rate change
  relocks on the ring's trimmed mean, only when its kept intervals are one rate (a burst of losses
  is not), and drops what it raised; a fall takes back held raises, so frames worked off back to
  back after a stall are no loss; a stall or a no-signal pause counts all its periods). The module
  doc lists what timestamps cannot tell; the two that matter on the rig: latch-halving (30 of 60 fps
  for 28 frames or more) relocks and reads 0 (`capture_fps` and the status show it), and a card on
  its own clock that skips a slot for a slow source reads a loss (then `source_rate_ppm` is near 0
  and the count rises evenly). PR 94 review: pairwise interval cancels counted a late frame whose successor
  was also late, and a median-seeded period never recovered from a wrong seed (and heavy jitter
  pulled the median to 2 P). Never use the phase
  tracker's `hidden_drops` for loss: it is a stamping heuristic (a frame one period late counts one,
  a stall past `MAX_SEQ_ADVANCE` re-seeds and counts none; PR 94 review). `source_rate_ppm` =
  `CapturePhase::source_rate_ppm`, against the EMIT grid, null without genlock and a minute after a
  re-seed.
- **Is a skip (`capture_gap_pictures`, `DEQUEUE STALL` ~30 ms, sequence continuous) the host's or the card's?**
  Trace the USB: bpftrace `kprobe:uvc_video_complete` against `kprobe:usb_submit_urb` keyed by the
  URB pointer (`arg0` in both). No completion for a frame period with no long completion-to-resubmit
  turnaround before it = the host was ready and the card sent nothing. On PP cam7 (19.12.2026,
  35 min, vstack#97 issuecomment-7864420728): one 16.96 ms gap = the one skip; 3035 turnarounds over
  0.4 ms (max 2.2 ms) caused none. The card is an ezcap `CAM  LINK 4K` (32ed:3701) on all four PP
  boxes; it skips only with a picture on HDMI. bpftrace `map++` from two CPUs loses counts, so do
  not count URBs in flight with it. Never start bpftrace on a live PP camera: each start cost cam7
  ~0.75 s of picture at strih-pp (+24 and +23 `underruns`); use a camera that is off the program.
- **A card skip is no loss on JPEG XS:** 30 of the 60 pictures go, and `jxs_fill_slot` sends the next
  captured one in a skipped slot (`slot_fills`). Only the 60 fps NDI output repeats a picture.
- **Nice -10 does not protect the encoder from other services (vstack#97, 19.12.2026):** the cameras
  run the cgroup `cpu` controller, so nice counts only inside `vcapture.service`; by default it has
  `cpu.weight` 100, like each service, and `user.slice` (ssh) weighs as much as all of
  `system.slice`. An ssh login or `cambox-mgmt-selfcheck` took one frame's encode from 24 to 72-98 ms,
  and strih-pp concealed slices with `asked_datagrams=0` (sent late, not lost). The units are
  camera-box's; the fix asked for is `CPUWeight`, not SCHED_FIFO (that would run ahead of the
  uvcvideo kworkers on core 0).
- **The test painter touches as little memory as it can (vstack#95, camera-box#1614):** it runs on
  the box whose USB capture it measures (cam2), and its card re-timed ~470 times an hour with the
  painter on, 0 in 80 s with it off. `probe::scene::Scene` keeps the dual-QR canvas and redraws only
  the changed QR, aux mark and ball; `Stale` keeps what each of the two screen buffers still lacks, so
  `KmsPresenter` copies 4.0 MB a frame to the screen instead of 8.3 (dev1: 1.3 ms a frame instead of
  2.7). The picture is byte for byte the one from scratch (`scene_tests.rs`): a new layer goes into
  `Scene` in the painter's order and into `from_scratch` there. Each screen buffer is mapped once
  (`rig_core::mapping::Mapping`), the flip wait is one `poll`, and the list of painted frames is kept
  only for a run that reads it. Mapping once alone did not stop the loss in vdisplay (vstack#51:
  0 faults, 58.6-58.9 of 60 fps); less memory traffic did. Whether this is all of cam2's
  disturbance is open until it is read there (the USB marker sound is the other suspect:
  `--audio-marker=false`).
- **The painter's pilot tones (vstack#151) may sound on the rig only while the E2E records** (owner
  23.12.2026, camera-box#1659), so never try them on cam2 by hand. How to ask for them:
  `src/pilot_tones.rs`. The painter's sound is tested without a card: ALSA's `file` device into a FIFO,
  where the reader sets the pace (`qpsk_emit_tests.rs`).
- **A re-plugged card can deliver only corrupted buffers until a fresh open (vstack#104, PP cam4
  18.12.2026):** every buffer carried V4L2_BUF_FLAG_ERROR at 30 Hz instead of 60, and a restart of
  vcapture healed it. The #944 emit-freeze watchdog (`emit_freeze::EmitLiveness`) is armed by the
  first good emit or, before any, by the first corrupted buffer, so this restarts after 15 s
  (exit 81). To read why uvcvideo flags a buffer, use a one-second trace:
  `echo 0x480 > /sys/module/uvcvideo/parameters/trace; sleep 1; echo 0 > ...`.
  - "Marking buffer as bad (error bit set)" means the device set the UVC error bit.
  - Clean "Frame complete (EOF found)" lines mean a payload size other than `dwMaxVideoFrameSize`
    (`uvc_video_validate_buffer`).
  - To see the card's own output, stop vcapture for a few seconds and run
    `v4l2-ctl -d /dev/videoN --set-fmt-video=... --set-parm=60 --stream-mmap=4 --stream-count=6
    --verbose`. It prints each buffer's `bytesused` and flags.
- **The production NDI send runs on its own `ndi-send` thread (vstack#97 item 5, v1.9.12):**
  `NDIlib_send_send_video_v2` blocks behind a late receiver. On the capture thread, 37-100 ms
  blocks emptied the 4-buffer V4L2 queue and lost captured frames (PP 18.12.2026, shading's
  receiver on strih-pp). `ndi_send_thread`:
  - The hand-off never waits: one job waits at most, and a newer one replaces it.
  - The loss is NDI only: `frames_dropped_busy`, and `frames_sent` = what the thread finished.
  - The thread runs on the capture core at SCHED_FIFO 45, where 1.9.9's capture thread ran the
    same NDI encode (~53 % of a core); the capture (FIFO 90) preempts it on every frame, and 45
    stays below a PREEMPT_RT kernel's IRQ threads (50) on that core. SCHED_OTHER there got 44 %
    beside the NDI SDK's `ndis:*` threads and dropped 14 % of the NDI frames (1.9.14); on the
    general cores SCHED_OTHER still dropped ~6 %. Live tests on cam6 18.12.2026 (vstack#97).
    Never on the general cores at FIFO:
    there the JPEG XS encoders (`jxe-*`) and the packet thread `jxs-send` run, at FIFO 5 since
    2.4.2 (next point), and 1.9.12's `ndi-send` at FIFO 60 on cores 0,1
    preempted them: cam6/cam7 lost slices at strih-pp from its restart (vstack#97 regression).
    Before giving a new thread FIFO, read `ps -L -o tid,psr,cls,rtprio,pcpu,comm` on a camera.
  - **The encoder runs at SCHED_FIFO 5 (vstack#182, `jxs_send::camera_fifo`).** Nice -10 was not
    enough: a thread of the monitor (nice 9) that already runs keeps the core until its slice ends,
    and that made the slowest pictures on cam5 28-58 ms long, 19 without a monitor.
    - A camera takes it by itself only where the kernel's copy workers run on other cores
      (`/sys/devices/virtual/workqueue/cpumask`, 4 on every camera since camera-box#1639). Else it
      stays SCHED_OTHER and the log says so. `CAMERA_BOX_JXS_FIFO_PRIO=off` switches it off.
    - An encode is ~13 ms long, so a new thread on cores 0,1 that must not wait that long needs
      FIFO above 5, as the intercom's sound (10) and dsync (50) have.
    - Compare `encode_ms` only between lines with the same `bpp=`; a loss at the receiver steps it
      from 8 to 4 in seconds.
  - Reading a live PP camera costs its JPEG XS.
    - A `journalctl` over hours of journal runs on cores 0,1 next to the encoders (SCHED_OTHER before 2.4.2).
    - Example: one fleet call at 02:06:47 on 19.12. read 5 h three times. That window showed
      `encode_ms` max 171, `dropped_busy` 9 and 52 lost slices at strih-pp (vstack#97).
    - Read `--since` a few minutes, or video.json.
    - For a longer read, run `chrt -i 0 nice -n 19 ionice -c3 journalctl`: SCHED_IDLE runs only
      when the encoders leave a core free. One run's last value: `--since <start> --until <stop> -n 300`;
      without `--since`, `-n` can return a line of the next run.
    - Give `--since` a full date: after midnight a bare `HH:MM` means today, and reads nothing.
  - **One camera encodes slower than the others: read its power limit first (vstack#97).** The N150
    boards come with a 10 W long-term limit (PL1), the N100 boards with 15 W. The clock still reads
    2.9 GHz on the limit, and `rig-awake check` says OK.
    - The sign: `convert_ms` 0.6 in the first two windows after a start, then 1.9 and
      `encode-slow` at 4-5 bpp for good (since 1.9.19 it may just hold its level: read `encode_ms`); every ssh login or self-check delays a frame to 35-76 ms.
    - The read: `constraint_0_power_limit_uw` in `/sys/class/powercap/intel-rapl:0` against
      `energy_uj` over 5 s. Use equals limit = throttled.
    - 15 W on PP cam6/cam7 (19.12.2026): encode 21 to 14.4 ms, back at 8 bpp, 0 of 25 jobs over
      35 ms. The permanent setting is camera-box's (camera-box#1614).
    - At 15 W the next limit is heat: these boards slow down at 85 °C, 20 °C below the chip's own
      105 °C. The firmware sets and locks that point (`intel_tcc_cooling: TCC Offset locked`), so only
      better cooling on site helps. The sign: `package_throttle_count` in
      `/sys/devices/system/cpu/cpu0/thermal_throttle/` rises every second (cam7 20.12.2026: 82-87 °C,
      +265 in 5 s, 39 % of the time at 8 bpp; cam5 and cam6 +0).
  - **Repeated/skipped frames in camera-box's E2E are not always the camera's.** In
    `strih-partial-<run>.json` compare strih's own burn (run id 911002) `gen_ts_ns` from frame to
    frame: ticks of ~35 ms before a skip, and `dropped_due` growing on every input in the same
    5 s, mean strih's OBS render loop fell behind.
  - #944 counts a hand-off as dispatched.
  - A send stuck 25 s exits 82.
  - The shutdown join is bounded at 2 s.
  - The burn (probe) thread still sends where it emits.
- **The Windows probe build compiles the lib** (recording-verdict and the OBS gates). Linux-only
  re-exports such as `crate::affinity` and `crate::capture` break it, even inside a `const`
  assert: gate those items with `#[cfg(target_os = "linux")]`. Check before pushing:
  `cargo check -p vcapture --features probe --lib --target x86_64-pc-windows-gnu`.
- **The cameraman preview has three pictures (vstack#119, owner 21.12.2026).**
  - A double press cycles strih interkom, the local camera, then layout 3, then back. A start shows the one `monitor.start` names.
  - Layout 3: the camera at 3/4 of the area, centred at the top, with autofocus's faces drawn on it. autofocus's two panels sit beside it, four tiles below. The area is the largest 16:9 part of the screen at its top left, at most 1920x1080.
  - The tiles are the quadrants of the strih scene "Interkom", cut from the interkom NDI feed even on a box whose preview shows another source. The order is Ableset (bottom right), Camera info (bottom left), PVW (top left), PGM (top right) (`TILE_QUADRANTS` in `av/preview`). A change to that scene on a strih moves the tiles, so check it there before blaming the camera.
  - autofocus (127.0.0.1:8797, autofocus#5) is read 4 times a second, only while layout 3 shows:
    - `/api/faces` gives the faces;
    - `/api/panels` gives both side panels as ready BGRA pixels, with an ETag (owner: "autofocus veci daj robit autofocusu"). What they show is autofocus's business.
    - Without autofocus there are no faces, and the panels go black after 1 s.
  - Threads:
    - `preview-tiles` lives as long as the display loop and holds an NDI receiver only while layout 3 shows. One thread, so presses never stack receivers.
    - `preview-af` is per showing and not joined. One turn has a 200 ms budget per read.
  - One showing is the whole screen, 8.3 MB, with each camera picture (30 a second). Tiles and panels make no showing of their own while the camera runs: they go with its next picture (`show_due`).
  - Its drawing reaches the card. On cam5 (4 cores, vcapture's drawing on CPUs 0-1, 21.12.2026) layout 3 took vcapture from 151 % to 187 % of a core. In that hour the card re-timed 58 times instead of 1, and the grid crossed 8 times instead of 3. No captured picture was lost.
    - The CPU cost was `draw_scaled` converting pixel by pixel. Four pixels at a time (`fours.rs`, vstack#205) the camera's picture takes 0.5 ms on dev1 and 1.7-2.1 ms on the cameras' N150 and N100, by table it took 4.7 and 10.9 ms. All ways of drawing must give the same pixels as `sample`; the tests compare them.
    - The tiles ask for UYVY, ten times a second, through `NdiReceiver::frame_sync`. With nstack a picture nobody takes is not decoded, and BGRX would convert the whole 1080p picture for the quarter of it that is drawn.
    - Before and after you change what layout 3 draws, time it on dev1: `cargo run --release -p preview-layout --example time_draw`.
    - Then compare an hour on a camera off the program: `#1482 capture phase step` lines per 10 min, `crossings=`, and the CPU from systemd's `Consumed` line (or `/proc/<pid>/stat` utime+stime). Compare the same hour on another camera whose preview shows strih interkom, not layout 3. Read the journal with the `chrt -i 0 nice -n 19 ionice -c3 journalctl --since <full date>` form above.
    - The CPU load itself is not what re-times the card: the local camera picture costs as much (175 %) and re-times 8 times an hour. More memory traffic is not either (an artificial load above layout 3's: 1 step in 25 min). See the next point.
  - The pure part is the `preview-layout` crate (`av/preview`), tested pixel by pixel. It is a crate of its own because inside vcapture each mutant would rebuild the capture program (~40 s, and 310 mutants overran the shards). The loops in `ndi_display.rs` are excluded from mutation like vdisplay's device code.
  - video.json `display.mode` (`interkom` / `camera` / `camera_info`) reads the switch itself, so a press shows at once.
  - Checking it on a camera, without the button:
    - `systemctl kill -s SIGUSR1 --kill-whom=main vcapture.service` is one double press (owner 13.11.2026). Two of them show layout 3, a third returns to strih.
    - The picture cannot be read from the box any more: with `presenter` `kms` `/dev/fb0` is black (vstack#178). Read `display` in video.json, and look at the monitor for the picture itself.
- **The preview is shown through the graphics card (vstack#178, owner 26.12.2026: the camera's picture fell apart into lines):**
  - `/dev/fb0` is one page here, and the monitor reads it while it is being written. `operator_screen.rs` draws into the one of two card pages the monitor does not read and turns to it at the refresh. A part of the screen written on its own would be missing from every second picture, so each picture is a list of parts that cover the whole screen.
  - vcapture is DRM master while it shows, so nothing else can drive the card's outputs: the test painter and vdisplay need `CAMERA_BOX_NO_DISPLAY=1` on vcapture, as they did for `/dev/fb0`.
  - It takes over the outputs the kernel's console drives, in the console's modes (`video=` on the kernel's command line), and gives them back when the monitors change, on a failure and at the camera's off. `card_pages.rs` runs only on a card with a monitor.
  - Try a change to `card_pages.rs` in a virtual machine first: `cargo build --release -p vcapture --example operator_monitor`, then qemu (no kvm on dev1, it runs without) with the kernel of `apt-get download linux-image-$(uname -r)`, a busybox initrd with the `virtio-gpu` module, `-device virtio-gpu-pci,max_outputs=2` and `video=Virtual-2:1024x768@60e` for a second monitor. Take pictures of the monitors over QMP `screendump`, unplug with `echo off > /sys/class/drm/card0-Virtual-1/status`. A forced `status` is no real plug event. For one, let qemu change the outputs (`-vnc unix:…,display=g,head=1` and the desktop size a VNC client sets, 0x0 = unplugged), then `echo detect` into that connector's `status`, since virtio-gpu does not look by itself. Done so on 26.12.2026: shown on both, refused beside another master, unplugged and back, a second one plugged in while the picture ran, given back at the end, black after `kill -9`.
  - Refused (another master, no output): the picture goes to `/dev/fb0` as before, one WARN a reason, asked again every 10 s. video.json `display.presenter` says which: `kms` or `fbdev`.
  - The test painter (`frame-probe`) waits instead, without an end (vstack#189; the same virtual machine shows it, with `operator_monitor <s>` as the program that holds the card): a film held cam2's card for hours, and `/dev/fb0` is not on the screen while another program is the card's master. Its line for that must hold neither `page-flip` nor `falling back to fbdev`: dcontroller and mediabox read the presenter from the log by those words.
  - `/dev/fb0` stays open in both cases, because camera-box's `rig-mode.sh` reads with `fuser` from it whether the preview runs.
- **The card re-times when the kernel's USB copy workers wait for a CPU (vstack#95, vstack#119, 22.12.2026):**
  - `uvcvideo` copies the card's data in unbound kernel workers (`kworker/u*`, nice -20), and a USB request goes back to the card only after its copy. All vcapture's normal threads, dsync (FIFO 50) and the test painter (FIFO 40) run on CPUs 0-1, where these workers may run too.
  - A hold of 1.4-1.7 ms was followed 0.5 s later by a `#1482 capture phase step` line (cam5, 22.12.2026).
  - With the workers on CPU 2 only (`/sys/devices/virtual/workqueue/cpumask` 7 -> 4), layout 3 went from 35 steps an hour to 12. The setting is the box's: camera-box#1639.
  - What was left there is `process_srcu`, 1-2 ms on the same CPU 2: systemd (PID 1) drops its inotify watches at every unit start or stop, so also at an ssh login. `systemd-run --wait /bin/true` every 2 s reproduces it. Nice -20 and the scheduler feature `NO_RUN_TO_PARITY` do not help, SCHED_FIFO 1 does (12 waits a minute to 0): `usb_workers.rs` keeps the workers there. The cpumask is still needed: dsync and the painter are FIFO 40-50 on CPUs 0-1.
  - Do not read a worker's time from `workqueue_execute_start`/`_end`: it holds the sleeps too. Take `sched_switch` on the CPU.
  - To see it: bpftrace, `kprobe:uvc_video_complete` against `kprobe:usb_submit_urb` keyed by `arg0`, print turnarounds over 700 us. On the strih picture there were 2 in 7 min, with layout 3 82 in 2 min. Not on a camera on the program (see above).
  - A comparison camera needs no monitor: from 2.13.0 on it draws all the same (next point).
- **The cameraman's picture is drawn always, also without a monitor (vstack#207, owner 30.12.2026: "zapnem monitor a polka veci nejde").**
  - Never tie work to a connected monitor again: a camera ran for hours without the load, and a monitor switched on in a service brought it all at once. Without one the same picture goes into two pages of memory (`operator_screen.rs`), 14.9 against 15.7 % of a core on cam5.
  - The kernel makes `/dev/fb0` only with the first monitor of a box, in that monitor's size, and keeps that size until the box restarts. An output forced on without a monitor (`echo on > /sys/class/drm/card0-HDMI-A-1/status`, undone with `detect`) gives 1024x768: on a box without `/dev/fb0` that stays for the next real monitor.
  - `CAMERA_BOX_NO_DISPLAY=1` still switches all of it off.
- **video.json `display` (vstack#106) is the cameraman HDMI preview, for dcontroller#294:**
  - `display_status::DisplayStatus` is written by the display thread.
  - On and showing = `connected && drawing`: a picture was shown within 2 s. With `presenter`
    `fbdev` it cannot see a screen another DRM master took over. `drawing` with `presenter` `memory`:
    no monitor is there. `connected` without `drawing`: no picture comes (`state`, for example no interkom), or a fault
    (`last_error`). A monitor that is plugged in and dark is missing in `connectors`; when no other
    one is lit and the card is refused, `last_error` names it, once a picture is to be shown.
  - An unknown sysfs layout reads `connected` once `/dev/fb0` is open.
- **`all_cambox_av_sync.flip_corrected` (vstack#145, `av_flip_time`):** cam2's display is ~17 ppm fast and
  drives every camera's HDMI, so each picture waits 0 to 16.7 ms for its slot of the 60 Hz grid and
  today's A/V walks. `WRAP_PHASE_MS` (15.2) was read from ONE step (release test 2094533799); a camera
  path of another length moves it: corrected values 16.7 ms apart near the step are the sign (then read the step anew).
  Two recordings can still differ by ~11 ms: most likely the file's own audio start (libobs rounds it to
  one AAC packet when the recording joins the running stream encoder), which the tool cannot see.
- **vcapture's memory after many off/on rounds is no leak (vstack#134):** `malloc_trim` leaves the free
  end of each thread's malloc area, 300 MB and more; 1.1 MB of it was in use (cam3, 23.12.2026).
