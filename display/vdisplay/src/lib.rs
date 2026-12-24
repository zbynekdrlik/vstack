//! vdisplay, the vstack program display (vstack#51): one NDI source's picture on a local HDMI
//! output and its sound on an ALSA device, a standalone service camera-box pins and installs (the
//! way dstack ships dlisten). The config is one JSON file, read and replaced live over HTTP.

pub mod api;
pub mod audio;
pub mod comeback;
pub mod config;
pub mod counters;
pub mod cpus;
pub mod draw;
pub mod finder;
pub mod kms;
pub mod libraries;
pub mod limiter;
pub mod pipeline;
pub mod present;
pub mod rate_match;
pub mod screens;
pub mod sound_pause;
pub mod usage;
pub mod wall;

pub use rig_core::console;
