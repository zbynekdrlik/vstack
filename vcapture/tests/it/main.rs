//! Every integration test of this crate, in one program (vstack#135): a file of its own under
//! `tests/` is a program of its own, and 109 of them took most of the build folder.
//!
//! A new test file needs its `mod` line here, with `#[cfg(...)]` for the features it uses
//! (`local_build_policy_bounds_target` fails on a file without one). Run them with `cargo nextest`,
//! as CI does: it gives each test a process of its own, which some need (`cambox_status_91` sets an
//! environment variable, `power_cycle_leak_134` counts the process's threads and descriptors).

mod genlock_audio_pairing_lift;
mod genlock_n1_lift;
mod support;

mod asrc_compensator_parity_1367;
mod asrc_compensator_stamp_parity_1425;
mod asrc_endpoint_jitter_1084;
mod aux_sender_budget_879;
#[cfg(feature = "probe")]
mod aux_tick_colocated_fixture_decode_1270;
#[cfg(feature = "probe")]
mod aux_tick_fixture_decode_1196;
mod av_run_pairing_clip_1404;
#[cfg(feature = "probe")]
mod av_run_recording_1404;
#[cfg(feature = "probe")]
mod av_sync_decode_plan_1404;
mod av_sync_dock_streaming_decoder_1381;
#[cfg(feature = "probe")]
mod av_sync_painter_head_1404;
#[cfg(feature = "probe")]
mod av_sync_painter_request_1404;
mod build_id_1593;
#[cfg(feature = "probe")]
mod burn_echo_fixture_decode_1367;
#[cfg(feature = "probe")]
mod burn_fixture_decode;
#[cfg(feature = "probe")]
mod burn_payload_parity;
#[cfg(feature = "probe")]
mod burn_reframed_fixture_decode_1370;
mod burn_regions_cpp_parity_1370;
mod burn_tick_cache_parity;
#[cfg(feature = "probe")]
mod burn_tight_box_fixture_decode_1367;
mod cambox_status_91;
mod cambox_video_input_1592;
mod cambox_video_jumbo_1543;
mod cambox_video_lost_93;
mod cambox_video_stats_1540;
mod camera_config_126;
#[cfg(feature = "probe")]
mod dead_output_liveness;
mod delivery_spread_gate;
mod display_status_106;
mod distroav_jxs_output_1387;
mod distroav_jxs_source_1387;
mod drm_output_audio_1424;
mod drm_output_retry_1424;
mod drm_output_view_mv_budget_1346;
#[cfg(feature = "probe")]
mod endpoint_sequence;
mod first_open_134;
#[cfg(target_os = "linux")]
mod frame_tap_114;
#[cfg(feature = "probe")]
mod full_span_endpoint;
mod genlock_audio_asrc_basis_parity_1425;
mod genlock_audio_buffering_parity_1367;
mod genlock_audio_buffering_wiring_1367;
mod genlock_audio_pairing_parity;
mod genlock_audio_relabel_pending_parity_1381;
mod genlock_audio_step_hold_parity_1381;
mod genlock_fifo_relabel_parity_1372;
mod genlock_grid_parity_1355;
mod genlock_idle_class_1302;
mod genlock_jxs_indicator_1387;
mod genlock_jxs_state_parity_1387;
mod genlock_lock_state_parity;
mod genlock_n2_grid_parity_1367;
mod genlock_phase_baseline_1302;
#[cfg(feature = "probe")]
mod genlock_preload;
mod genlock_qpc_wall_step_parity_1372;
mod genlock_relock_selection_parity;
mod genlock_relock_stale_parity_1367;
mod genlock_shallow_depth_parity_1367;
mod genlock_shallow_sticky_parity_1367;
mod genlock_wall_step_parity_1372;
mod harness_cambox_video_wiring_1540;
mod harness_capture_phase_wiring_1367;
mod harness_genlock_jitter_report;
mod harness_mv_fps_gate;
mod harness_phase_sync_gate;
mod harness_qpsk_probe_decision_1324;
mod harness_send_stagger_1242;
mod harness_stamp_offset_step_1372;
mod imag_leg_gate;
#[cfg(feature = "probe")]
#[cfg(all(target_os = "linux", feature = "jxs"))]
mod jxs_burn_1387;
#[cfg(all(target_os = "linux", feature = "jxs"))]
mod jxs_loopback_1387;
#[cfg(all(target_os = "linux", feature = "jxs"))]
mod jxs_receiver_1387;
mod jxs_wiring_1387;
#[cfg(feature = "probe")]
mod kms_pitch_roundtrip;
#[cfg(feature = "probe")]
mod leading_trim;
mod local_build_policy_bounds_target;
#[cfg(target_os = "linux")]
mod log_filter_1487;
#[cfg(target_os = "linux")]
mod log_filter_vstack_1569;
#[cfg(feature = "probe")]
mod measurement_clip_decode_1404;
mod multi_source_window_1367;
mod ndi_reannounce;
mod ndi_send_dropped_97;
mod no_device_828;
mod no_hand_rolled_tempdirs_1409;
mod obs_backup_retention;
mod obs_frame_stamp_parity_1367;
#[cfg(feature = "probe")]
mod obs_log_gpu_audit;
#[cfg(feature = "probe")]
mod painter_wall_pacing;
mod partial_schema_gate;
mod power_button_1539;
#[cfg(feature = "jxs")]
mod power_cycle_leak_134;
mod power_memory_134;
mod power_state_134;
mod probe_tools_release_72;
mod qpsk_channel_pick_parity_1367;
mod qpsk_channel_select_fixture_1367;
mod qpsk_marker_scan_1381;
#[cfg(feature = "probe")]
mod qpsk_probe_channels_1367;
#[cfg(feature = "probe")]
mod recording_codes_187;
#[cfg(feature = "probe")]
mod recording_decode;
#[cfg(feature = "probe")]
mod recording_latency_decode;
#[cfg(feature = "probe")]
mod recording_verdict;
#[cfg(feature = "probe")]
mod recording_verdict_merge_gate_exit_code;
mod recordings_retention;
mod resolume_verdict_pipeline;
#[cfg(feature = "probe")]
mod settle_trim_wall_clock;
#[cfg(feature = "probe")]
mod soak_first_cut_burn_domain_1367;
#[cfg(feature = "probe")]
mod switch_schedule_continuity;
mod tear_detect_781;
mod tear_detect_imag_no_projection_1316;
#[cfg(feature = "probe")]
mod tear_detect_torn_fixture_1196;
#[cfg(target_os = "linux")]
mod usb_workers_119;
mod verdict_gate_strict_fold_1242;
