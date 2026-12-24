//! vstack#130: a test picture for a box with several HDMI outputs, one NDI source per output
//! (`WALL-1`, `WALL-2`, ...), all sent in step at 1080p60 on one clock.
//!
//! Each picture carries a white bar that moves 16 px a frame (a dropped or late picture is a
//! visible jump, a bar that is not in one line across the outputs is a sync error) and its frame
//! number as 16 black or white blocks along the top, for a camera filming the outputs. The rest
//! is a fixed textured picture, so the stream has a real picture's size.
//!
//! The first `black` seconds are black, as from a program that starts anew (vstack#148).
//!
//! `cargo run --release -p av-ndi --example ndi_wall -- [outputs] [secs] [black] [sdk|nstack]`

use av_capture::capture::FrameRate;
use av_ndi::ndi::{NdiLibrary, NdiSender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const W: usize = 1920;
const H: usize = 1080;
const FPS: u64 = 60;
const BAR: usize = 32;

/// A UYVY picture with texture: a gradient and a little noise.
fn background(output: usize) -> Vec<u8> {
    let mut seed = 0x9e37_79b9u32 ^ output as u32;
    let mut out = Vec::with_capacity(W * H * 2);
    for y in 0..H {
        for x in 0..W {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let luma = 40 + (x * 80 / W + y * 60 / H) as u8 + (seed & 7) as u8;
            let chroma = if x % 2 == 0 {
                128 + 20 * output as u8
            } else {
                118
            };
            out.extend([chroma, luma]);
        }
    }
    out
}

fn fill(data: &mut [u8], x: usize, y: usize, w: usize, h: usize, luma: u8) {
    for row in y..y + h {
        for px in x..(x + w).min(W) {
            data[(row * W + px) * 2 + 1] = luma;
        }
    }
}

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let outputs: usize = args.next().map(|a| a.parse()).transpose()?.unwrap_or(3);
    let secs: u64 = args.next().map(|a| a.parse()).transpose()?.unwrap_or(60);
    let black: u64 = args.next().map(|a| a.parse()).transpose()?.unwrap_or(0);
    let library = match args.next().as_deref() {
        None | Some("sdk") => NdiLibrary::Sdk,
        Some("nstack") => NdiLibrary::Nstack,
        Some(other) => anyhow::bail!("{other}: sdk or nstack"),
    };
    let rate = FrameRate {
        numerator: FPS as u32,
        denominator: 1,
    };
    let start = Instant::now() + Duration::from_secs(2);
    let threads: Vec<_> = (1..=outputs)
        .map(|n| {
            std::thread::spawn(move || -> anyhow::Result<u64> {
                let mut sender = NdiSender::with_library(library, &format!("WALL-{n}"), rate)?;
                let clean = background(n);
                let mut picture = clean.clone();
                let (mut total, mut late, mut worst) = (0, 0, Duration::ZERO);
                for frame in 0..secs * FPS {
                    let x = frame as usize * 16 % W;
                    picture.copy_from_slice(&clean);
                    fill(&mut picture, x, 0, BAR, H, 235);
                    for bit in 0..16 {
                        let luma = if frame >> bit & 1 == 1 { 235 } else { 16 };
                        fill(&mut picture, 64 + bit * 112, 40, 96, 96, luma);
                    }
                    if frame < black * FPS {
                        for px in picture.as_chunks_mut::<2>().0 {
                            *px = [128, 16];
                        }
                    }
                    let due = start + Duration::from_nanos(frame * 1_000_000_000 / FPS);
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    let timecode = (frame * 10_000_000 / FPS) as i64;
                    sender.send_frame_data_with_timecode(
                        &picture,
                        W as u32,
                        H as u32,
                        v4l::FourCC::new(b"UYVY"),
                        W as u32 * 2,
                        timecode,
                    )?;
                    // sent over half a frame late: the receiver is not to blame for it. Told every
                    // 10 s with the time, to hold against what the receiver lost in them
                    let behind = due.elapsed();
                    if behind > Duration::from_micros(500_000 / FPS) {
                        late += 1;
                        worst = worst.max(behind);
                    }
                    if frame % (10 * FPS) == 10 * FPS - 1 {
                        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
                        eprintln!("{} WALL-{n} late {late} worst {worst:?}", now.as_secs());
                        (total, late, worst) = (total + late, 0, Duration::ZERO);
                    }
                }
                Ok(total + late)
            })
        })
        .collect();
    for (n, t) in threads.into_iter().enumerate() {
        let late = t.join().expect("sender thread")?;
        println!("WALL-{}: {} pictures, {late} sent late", n + 1, secs * FPS);
    }
    Ok(())
}
