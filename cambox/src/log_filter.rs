//! The camera-box binary's log filter. `tracing` targets are module paths, so every crate that
//! logs for this binary is named here: a crate left out is filtered out silently, WARNs included
//! (issue 1487, `rig_core::affinity` carries the pin and realtime failure lines; issue 1569,
//! `av_capture::capture` carries the `capture device dropped` line the issue-1482 window scope
//! reads, and `av_ndi` the NDI sender lines).

/// The `EnvFilter` directives of the camera-box binary.
pub fn directives(debug: bool) -> &'static str {
    if debug {
        "camera_box=debug,camera_box_jxs=debug,rig_core=debug,av_capture=debug,av_ndi=debug,grafton_ndi=debug"
    } else {
        "camera_box=info,camera_box_jxs=info,rig_core=info,av_capture=info,av_ndi=info"
    }
}
