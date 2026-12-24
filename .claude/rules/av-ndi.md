---
paths:
  - "av/ndi/src/ndi.rs"
  - "av/ndi/src/ndi_gate_tests.rs"
  - "av/ndi/src/ndi_held.rs"
  - "av/ndi/src/ndi_recv_options.rs"
  - "av/ndi/src/ndi_send_handle.rs"
  - "av/ndi/src/ndi_library.rs"
  - "av/ndi/src/ndi_send_port.rs"
  - "av/ndi/src/ndi_send_port_tests.rs"
  - "av/ndi/src/ndi_send_tests.rs"
---

# av-ndi (the NDI SDK over dlopen)

- **No NDI header is vendored here.** Check a struct layout against DistroAV's public copy: `gh api repos/DistroAV/DistroAV/contents/lib/ndi/Processing.NDI.structs.h --jq .content | base64 -d`. Pin every `#[repr(C)]` frame struct with an `offset_of!` test (`the_video_frames_match_the_sdk_layout`, `the_audio_frame_matches_the_sdk_layout`, `the_metadata_frame_matches_the_sdk_layout`): a wrong offset reads garbage from the SDK and no other test notices.
- **Every frame `recv_capture_v3` returns must be freed**, an empty or unreadable one too (`recv_free_video_v2` / `recv_free_audio_v3`). Copy out what you need before the free.
- **Audio only reaches a receiver that passes an audio frame pointer** (vstack#49). `capture` passes one and returns `Received::{Video, Audio}`; `capture_frame` passes null, so the SDK hands it no audio frames. Audio arrives as planar float `FLTp` with `channel_stride_in_bytes` between planes; `capture` interleaves it. A frame's sizes come from the SDK header: check every one (positive width and sample rate, `MAX_VIDEO_*`, the `MAX_AUDIO_*` limits incl. the plane stride's padding: the stride decides where the next read starts) before any `from_raw_parts`, and rate-limit a per-frame WARN (first five, then every hundredth). A limit test holds one dimension at its maximum and the others small: a whole 8K frame is 141 MB.
- `ndi_gate_tests.rs` drives the real code over a stand-in function table (`fake_lib`). A new SDK function needs a `fake_*` stand-in that records a `Call`.
- **`capture_held` lends the SDK's video buffer** (vstack#51, `ndi_held.rs`): `HeldVideo` frees it (`recv_free_video_v2`) on drop, on any thread (the NDI docs sanction both). The SDK instance is `Arc<RecvInstance>`, shared by the receiver and every lent frame, so `recv_destroy` runs after the last one: a frame outliving a reconnect is sound, but it keeps the OLD receiver connected, so a consumer drops lent frames once drawn and clears them when the source goes. `capture` / `capture_frame` copy through the same header checks (`readable_len`).
- **`dropped_audio_frames`** (`NDIlib_recv_get_performance`, vstack#51) is what the SDK threw away because "they could not be de-queued fast enough" (docs.ndi.video, recv): our own lateness, never a network loss, which the SDK does not report.
- **`connect_with_options`** (vstack#51) creates the receiver with `RecvOptions { color: BgrxBgra | UyvyBgra, bandwidth: Highest | Lowest }` (SDK values 0/1 and 100/0, Processing.NDI.Recv.h, in `ndi_recv_options.rs`; the old constant names were swapped, the values were not). `connect_with` keeps the default (BGRX_BGRA, highest) for camera-box and obs; `options()` says what a receiver asked for. A UYVY_BGRA receiver still gets BGRA for a frame with alpha.
- **`NdiSender::handle()`** (vstack#139, `ndi_send_handle.rs`) sends sound and counts receivers from any thread. The SDK's handle lies in a `RwLock`: sends take it for reading (a blocking picture never holds up the sound), a re-announce and the drop for writing. Never call `send_destroy` outside the write lock. NDI packs the sound, so a sent sample does not come back bit for bit: `cargo run --release -p av-ndi --example ndi_sound` checks it over the real library (dev1 has it in `/usr/lib/ndi`).
- **A sender's port** (vstack#155, `ndi_send_port.rs`): the SDK takes the first free one from 5961 on, binds without `SO_REUSEADDR` and tells nobody, and receivers come back by port, not by name. So every create and destroy goes through `SendInstance`'s `NdiSendOps`. Before the destroy the listener is shut down first and the connections are reset after it: with the reset alone the SDK's receiver was back within a millisecond and its new connection stayed in TIME_WAIT (2 of 5 runs on dev1). `ndi_sound` prints the port; run twice, both must say 5961. A killed program runs none of this: `created` sets linger 0 on the new listener, its connections inherit it, and the kernel resets them (vstack#157). A receiver that connects between the SDK's `listen` and that has none, and after a crash some always knock: `maybe_reannounce` looks at the connections again every 2 s, so a program that sends must keep calling it (`ndi_wall` and `frame-probe` do not).
- **Two libraries** (vstack#154, `ndi_library.rs`): `RecvOptions::library` takes the closed SDK or nstack, our own with the same C functions (private repo, so vstack only opens its file `libnstack.so` at run time, from `NSTACK_DIR`). Senders and `NdiFinder` still take the SDK. To run everything here on ours, name it `libndi.so.6` in a folder and point `NDI_RUNTIME_DIR_V6` there.
