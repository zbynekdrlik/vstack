//! How long layout 3's drawing takes a frame (vstack#119): a 1920x1080 YUYV camera picture into
//! the 1440x810 camera area, and the four tiles from a 1920x1080 UYVY interkom picture. Run it
//! before and after a change to the drawing:
//! `cargo run --release -p preview-layout --example time_draw`.
//! On dev1 (Ryzen 7 5800X) four pixels at a time take 0.5 ms for the camera and 0.3 ms for the
//! tiles, on the cameras' N150 1.7 and 0.8 ms (vstack#205); by table they took 4.7 and 2.7 ms, and
//! 10.9 and 4.7 ms.

use preview_layout::{draw_scaled, draw_tiles, layout, Picture, Rect};
use std::hint::black_box;
use std::time::Instant;

const FRAMES: u32 = 200;

fn ms_per_frame(mut draw: impl FnMut()) -> f64 {
    for _ in 0..20 {
        draw();
    }
    let t = Instant::now();
    for _ in 0..FRAMES {
        draw();
    }
    t.elapsed().as_secs_f64() * 1000.0 / f64::from(FRAMES)
}

fn main() {
    let (w, h) = (1920u32, 1080u32);
    let data: Vec<u8> = (0..w as usize * h as usize * 2)
        .map(|i| (i * 7 % 251) as u8)
        .collect();
    let lay = layout(w, h);
    let stride = w as usize * 4;
    let mut canvas = vec![0u8; stride * h as usize];
    let mut tiles = vec![0u8; stride * lay.tile_row.h as usize];
    let picture = |fourcc: &[u8; 4]| Picture {
        data: &data,
        width: w,
        height: h,
        stride: w * 2,
        fourcc: u32::from_le_bytes(*fourcc),
    };
    let (camera, interkom) = (picture(b"YUYV"), picture(b"UYVY"));
    let whole = Rect { x: 0, y: 0, w, h };
    let camera_ms = ms_per_frame(|| {
        draw_scaled(
            black_box(&camera),
            whole,
            black_box(&mut canvas),
            stride,
            lay.camera,
        )
    });
    let tiles_ms =
        ms_per_frame(|| draw_tiles(black_box(&interkom), &lay, black_box(&mut tiles), stride));
    println!("camera {camera_ms:.2} ms a frame, tiles {tiles_ms:.2} ms a frame ({FRAMES} frames)");
}
