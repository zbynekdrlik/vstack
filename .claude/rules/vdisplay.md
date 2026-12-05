---
paths:
  - "display/vdisplay/**"
---

# vdisplay, the program display service (vstack#51)

- **What it is:** one NDI source's picture on a local HDMI output (KMS) and its sound on an ALSA device, a standalone service camera-box pins and installs (`vdisplay.service` + the `vdisplay-x86_64-linux` asset on the tag's GitHub release, job `release-vdisplay`). The owner named it (5.12.2026, "display alebo monitor"): never `view`/`vview`.
- **Config** is camera-box #1574's JSON shape (`version`, `video`, `audio`, `output`) with a KMS `card` instead of an fbdev device. `video.ndi_source` is an exact NDI name (a pin), `null` = the fleet default through av-ndi's preview resolver. `PUT /api/config` validates, saves atomically (temp + rename) and applies through a `watch` channel; a refused or unsaved config changes nothing.
- **Picture:** KMS only, never fbdev (a mapped fbdev ran at ~10 fps on a cambox and cannot set a mode without a cmdline + reboot). The mode is set at run time; a mode the sink does not list falls back to its CEA timing (`cea_timing`: an HDMI->SDI converter's EDID may leave out 1080p50). A frame counts as presented when its page flip completed. The newest frame wins: one never shown is replaced and counted `video_dropped`.
- **Sound:** cpal `=0.18.2` (dlisten's), device pinned by its ALSA PCM id (`alsa:<pcm>` through `device_by_id`, which finds only enumerated devices). Gain + a linked peak limiter (instant attack; the release lands when an f32 step stops moving it). The sound is aligned to the picture by the measured arrival-to-flip delay (`audio::align`, ±20 ms), no clock code (the clock stays with dsync).
- **Tests:** the decisions are pure (`pick_connector`, `pick_mode`, `draw`, `Queue`, `AudioPath`, `Config::load`); the device plumbing is excluded from mutants by function in `.cargo/mutants.toml`. This account cannot open `/dev/dri/card0`: the KMS and ALSA paths are verified on a cambox, only with camera-box's agreement.
- CI needs `libasound2-dev` in every job that builds the workspace (cpal's ALSA backend).
