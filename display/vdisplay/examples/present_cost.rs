//! vstack#51: what presenting a 1080p frame costs the process, the v0.1.37 way against the
//! held way, without a DRM card (a memfd stands in for the dumb buffer: shared memory faulted
//! in page by page, as a dumb buffer's mapping is).
//!
//! - per-frame (v0.1.37): the NDI frame copied into a fresh 8 MB Vec, the buffer mapped,
//!   drawn and unmapped each frame;
//! - held: the frame drawn straight from the source buffer into a mapping held for its life;
//! - map only / copy only: each half of the per-frame cost alone.
//!
//! `cargo run --release -p vdisplay --example present_cost [frames]`

use std::os::fd::{AsFd, FromRawFd};
use std::time::Instant;
use vdisplay::counters::minor_faults;
use vdisplay::kms::{draw_with, Mapping, Picture};

const W: usize = 1920;
const H: usize = 1080;

fn main() -> anyhow::Result<()> {
    let frames: usize = std::env::args()
        .nth(1)
        .map(|a| a.parse())
        .transpose()?
        .unwrap_or(300);
    let len = W * 4 * H;
    let fd = unsafe { libc::memfd_create(c"present-cost".as_ptr(), libc::MFD_CLOEXEC) };
    anyhow::ensure!(fd >= 0, "memfd: {}", std::io::Error::last_os_error());
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.set_len(len as u64)?;
    // the SDK's decoded frame
    let sdk: Vec<u8> = (0..len).map(|i| i as u8).collect();
    let mut xs = Vec::new();

    let run = |name: &str, f: &mut dyn FnMut()| {
        let (faults, t) = (minor_faults(), Instant::now());
        for _ in 0..frames {
            f();
        }
        let us = t.elapsed().as_secs_f64() * 1e6 / frames as f64;
        let per = (minor_faults() - faults) as f64 / frames as f64;
        println!("{name:>10}: {per:8.1} minor faults/frame, {us:8.1} µs/frame ({frames} frames)");
    };

    run("per-frame", &mut || {
        let copy = sdk.to_vec();
        let pic = Picture {
            data: &copy,
            width: W,
            height: H,
            stride: W * 4,
        };
        let mut m = unsafe { Mapping::new(file.as_fd(), 0, len) }.expect("mmap");
        assert!(draw_with(pic, m.bytes(), W, H, W * 4, &mut xs));
    });

    run("map only", &mut || {
        let pic = Picture {
            data: &sdk,
            width: W,
            height: H,
            stride: W * 4,
        };
        let mut m = unsafe { Mapping::new(file.as_fd(), 0, len) }.expect("mmap");
        assert!(draw_with(pic, m.bytes(), W, H, W * 4, &mut xs));
    });

    let mut held = unsafe { Mapping::new(file.as_fd(), 0, len) }?;
    // as open_card does: the buffer cleared (and so faulted in) once at open
    held.bytes().fill(0);
    run("held", &mut || {
        let pic = Picture {
            data: &sdk,
            width: W,
            height: H,
            stride: W * 4,
        };
        assert!(draw_with(pic, held.bytes(), W, H, W * 4, &mut xs));
    });
    run("copy only", &mut || {
        let copy = sdk.to_vec();
        let pic = Picture {
            data: &copy,
            width: W,
            height: H,
            stride: W * 4,
        };
        assert!(draw_with(pic, held.bytes(), W, H, W * 4, &mut xs));
    });
    Ok(())
}
