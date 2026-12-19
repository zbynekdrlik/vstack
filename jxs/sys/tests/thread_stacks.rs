//! vstack#97: a codec thread's stack is 1 MiB, not the process default of 8 MiB. vcapture locks
//! its memory (`mlockall(MCL_FUTURE)`), so the kernel fills every new stack at once: 32 MiB per
//! encoder open, which took 50-120 ms on the PP cameras (19.12.2026).
//!
//! Its own test binary: one process, one test, so the memory is exactly this test's.
#![cfg(target_os = "linux")]

use svt_jpegxs_sys::{Decoder, Encoder, EncoderSettings};

/// The writable private memory this process has mapped, in KiB, touched or not (`VmData`): a
/// thread's stack counts in full, the address space an allocator only reserves does not.
fn data_kib() -> i64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("status");
    let line = status
        .lines()
        .find_map(|l| l.strip_prefix("VmData:"))
        .expect("VmData");
    line.trim().trim_end_matches(" kB").parse().expect("a size")
}

#[test]
fn a_codec_thread_maps_one_mebibyte_of_stack() {
    let start = data_kib();
    let settings = EncoderSettings::issue_1387(256, 64).with_slice_threads(2);
    let mut enc = Encoder::open(settings).expect("encoder open");
    // 4 threads; the rest is the small session's own buffers
    let encoder = data_kib() - start;
    assert!(
        (4 * 1024..8 * 1024).contains(&encoder),
        "the encoder's 4 threads mapped {encoder} KiB"
    );
    let mut packets: Vec<Vec<u8>> = Vec::new();
    enc.encode_frame(|_, b, _| packets.push(b.to_vec()))
        .expect("encode");
    let before = data_kib();
    let _dec = Decoder::open(&packets.concat()).expect("decoder open");
    let decoder = data_kib() - before;
    assert!(decoder < 8 * 1024, "the decoder mapped {decoder} KiB");
}
