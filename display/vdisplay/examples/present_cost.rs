//! vstack#51: what presenting a 1080p frame costs the process, the v0.1.37 way against the
//! held way, without a DRM card (a memfd stands in for the dumb buffer: shared memory faulted
//! in page by page, as a dumb buffer's mapping is).
//!
//! - per-frame (v0.1.37): the NDI frame copied into a fresh 8 MB Vec, the buffer mapped,
//!   drawn and unmapped each frame;
//! - held: the frame drawn straight from the source buffer into a mapping held for its life;
//! - map only / copy only: each half of the per-frame cost alone;
//! - formats (v0.1.39): one frame drawn into a held buffer per output format: BGRX into
//!   XRGB8888 (8 MB), UYVY into UYVY (4 MB, a row copy), UYVY into YUYV (4 MB, byte pairs
//!   swapped), BGRA into UYVY (the per-frame fallback for a frame with alpha), with the bytes a
//!   frame moves through the draw and the scanout.
//! - scaled (v1.9.2): a UYVY source that is not 1920x1080 drawn into a 1080p UYVY / YUYV buffer
//!   (nearest-neighbour, the path a source like STRIH-PP takes), per source size.
//!
//! `cargo run --release -p vdisplay --example present_cost [frames]`

use std::os::fd::{AsFd, FromRawFd};
use std::time::Instant;
use vdisplay::counters::minor_faults;
use vdisplay::kms::{
    draw_frame, draw_with, ColumnMaps, Mapping, OutFormat, Picture, FOURCC_BGRA, FOURCC_BGRX,
    FOURCC_UYVY,
};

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
        println!("{name:>18}: {per:8.1} minor faults/frame, {us:8.1} µs/frame ({frames} frames)");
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

    // v0.1.39: the output formats, each drawn from the SDK's buffer into the held mapping
    let uyvy: Vec<u8> = (0..W * 2 * H).map(|i| i as u8).collect();
    let mut maps = ColumnMaps::default();
    for (name, fourcc, src, bpp, out) in [
        ("BGRX->XRGB", FOURCC_BGRX, &sdk, 4, OutFormat::Xrgb8888),
        ("UYVY->UYVY", FOURCC_UYVY, &uyvy, 2, OutFormat::Uyvy),
        ("UYVY->YUYV", FOURCC_UYVY, &uyvy, 2, OutFormat::Yuyv),
        ("BGRA->UYVY", FOURCC_BGRA, &sdk, 4, OutFormat::Uyvy),
    ] {
        let pitch = W * out.bpp() as usize / 8;
        let pic = Picture {
            data: src,
            width: W,
            height: H,
            stride: W * bpp,
        };
        run(name, &mut || {
            assert!(draw_frame(
                fourcc,
                pic,
                out,
                held.bytes(),
                W,
                H,
                pitch,
                &mut maps
            ));
        });
        println!(
            "{:>18}  {:.1} MB read + {:.1} MB written per frame; scanout {:.0} MB/s at 60 Hz",
            "",
            (W * bpp * H) as f64 / 1e6,
            (pitch * H) as f64 / 1e6,
            (pitch * H * 60) as f64 / 1e6
        );
    }

    // v1.9.2: the scaled UYVY draw, a source of each size into the 1080p buffer
    for (sw, sh, out) in [
        (1280, 720, OutFormat::Uyvy),
        (1280, 720, OutFormat::Yuyv),
        (720, 576, OutFormat::Uyvy),
        (1920, 1200, OutFormat::Uyvy),
        (3840, 2160, OutFormat::Uyvy),
    ] {
        let src: Vec<u8> = (0..sw * 2 * sh).map(|i| (i * 7) as u8).collect();
        let pic = Picture {
            data: &src,
            width: sw,
            height: sh,
            stride: sw * 2,
        };
        let name = format!("{sw}x{sh}->{}", out.name());
        run(&name, &mut || {
            assert!(draw_frame(
                FOURCC_UYVY,
                pic,
                out,
                held.bytes(),
                W,
                H,
                W * 2,
                &mut maps
            ));
        });
    }
    Ok(())
}
