---
paths:
  - "av/ndi/src/ndi.rs"
  - "av/ndi/src/ndi_gate_tests.rs"
---

# av-ndi (the NDI SDK over dlopen)

- **No NDI header is vendored here.** Check a struct layout against DistroAV's public copy: `gh api repos/DistroAV/DistroAV/contents/lib/ndi/Processing.NDI.structs.h --jq .content | base64 -d`. Pin every `#[repr(C)]` frame struct with an `offset_of!` test (`the_video_frames_match_the_sdk_layout`, `the_audio_frame_matches_the_sdk_layout`, `the_metadata_frame_matches_the_sdk_layout`): a wrong offset reads garbage from the SDK and no other test notices.
- **Every frame `recv_capture_v3` returns must be freed**, an empty or unreadable one too (`recv_free_video_v2` / `recv_free_audio_v3`). Copy out what you need before the free.
- **Audio only reaches a receiver that passes an audio frame pointer** (vstack#49). `capture` passes one and returns `Received::{Video, Audio}`; `capture_frame` passes null, so the SDK hands it no audio frames. Audio arrives as planar float `FLTp` with `channel_stride_in_bytes` between planes; `capture` interleaves it. A frame's sizes come from the SDK header: check every one (positive width and sample rate, `MAX_VIDEO_*`, the `MAX_AUDIO_*` limits incl. the plane stride's padding: the stride decides where the next read starts) before any `from_raw_parts`, and rate-limit a per-frame WARN (first five, then every hundredth). A limit test holds one dimension at its maximum and the others small: a whole 8K frame is 141 MB.
- `ndi_gate_tests.rs` drives the real code over a stand-in function table (`fake_lib`). A new SDK function needs a `fake_*` stand-in that records a `Call`.
