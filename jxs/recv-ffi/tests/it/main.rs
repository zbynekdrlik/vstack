//! Every integration test of this crate, in one program (vstack#135). A new test file needs its
//! `mod` line here. Run them with `cargo nextest`, as CI does: it gives each test a process of its
//! own, and `decoder_cores` finds the decoder's threads by name in its process.
#![cfg(target_os = "linux")]

mod abi;
mod decoder_cores;
mod loopback;
mod send_loopback;
