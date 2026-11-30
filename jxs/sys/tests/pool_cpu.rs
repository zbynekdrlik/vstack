//! vstack#35: a pipelined session reads the CPU time of its own library threads (the encoder pool,
//! `jxe-*`), so a slow frame can be split into "the encoder worked" and "the encoder's threads did
//! not run". The ids come from the threads the open created, never from /proc.
//!
//! Its own test binary with one test: the thread counts are exactly this test's threads.
#![cfg(target_os = "linux")]

use std::time::Duration;
use svt_jpegxs_sys::{open_pipelined, EncoderSettings, Picture};

const W: u32 = 256;
const H: u32 = 64;

fn encoder_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .expect("task list")
        .filter_map(|t| std::fs::read_to_string(t.expect("task").path().join("comm")).ok())
        .filter(|n| n.starts_with("jxe-"))
        .count()
}

fn picture(phase: usize) -> Picture {
    let mut p = Picture::new(W, H);
    let (y, u, v) = p.planes_mut().planes_mut();
    for (i, b) in y.iter_mut().enumerate() {
        *b = ((i * 7 + phase * 31) % 251) as u8;
    }
    u.fill(90);
    v.fill(160);
    p
}

#[test]
fn the_pool_cpu_is_its_own_threads_and_never_read_after_a_close() {
    assert_eq!(encoder_threads(), 0, "no encoder yet");
    let settings = EncoderSettings::issue_1387(W, H).with_slice_threads(3);
    let (input, output) = open_pipelined(settings).expect("open");
    let pool = encoder_threads();
    assert!(pool >= 5, "init, 3 pack and final at least: {pool}");
    assert_eq!(
        input.pool_threads(),
        Some(pool),
        "every encoder thread, nothing else"
    );
    assert_eq!(output.pool_threads(), Some(pool), "both halves");

    // idle: the pool waits on its semaphores and burns (almost) nothing
    let idle0 = input.pool_cpu_ns().expect("readable");
    std::thread::sleep(Duration::from_millis(100));
    let idle = input.pool_cpu_ns().expect("readable") - idle0;
    assert!(idle < 20_000_000, "an idle pool used {idle} ns in 100 ms");

    // coding: the pool's clocks advance, and both halves read the same clocks
    let busy0 = output.pool_cpu_ns().expect("readable");
    let mut pic = picture(0);
    for f in 0..40 {
        if let Err((_, e)) = input.submit(pic) {
            panic!("submit: {e}");
        }
        let (back, _) = output.recv_frame(|_, _, _| {}).expect("frame");
        pic = back;
        let (y, _, _) = pic.planes_mut().planes_mut();
        y[f] ^= 0x55;
    }
    let busy1 = input.pool_cpu_ns().expect("readable");
    assert!(busy1 > busy0, "coding 40 frames used no pool CPU");

    // a closed session never reads a clock again: its threads are gone, their ids reusable
    let _ = output.abandon();
    assert_eq!(input.pool_cpu_ns(), None);
    assert_eq!(output.pool_cpu_ns(), None);
    drop(input);
    drop(output);
    pool_gone();

    // a reopened session reads its own new threads, not a stale list
    let (input, output) = open_pipelined(settings).expect("reopen");
    assert_eq!(input.pool_threads(), Some(encoder_threads()));
    assert!(output.pool_cpu_ns().is_some());
    // dropping both halves without an abandon closes it too
    drop(input);
    drop(output);
    pool_gone();
}

/// The close joined the pool. A joined thread's /proc entry can linger a moment after its join
/// returns (the kernel reaps it after it clears its tid), so look again for up to 2 s.
fn pool_gone() {
    let gone = std::time::Instant::now() + Duration::from_secs(2);
    while encoder_threads() > 0 {
        assert!(
            std::time::Instant::now() < gone,
            "the close left the pool running"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
