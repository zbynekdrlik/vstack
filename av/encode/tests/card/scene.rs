//! A moving picture whose every byte the CPU knows: smooth, as a camera's, with a box that is at
//! another place in each picture.
#![allow(dead_code)] // each of the programs uses a part

use card_share::PixelFormat;

/// The pictures repeat after this many.
pub const LENGTH: u64 = 24;

/// Red, green and blue, 0 to 1.
fn colour(x: usize, y: usize, n: u64, width: usize, height: usize) -> [f32; 3] {
    let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
    let left = (n % LENGTH) as usize * width / 32;
    let boxed = (left..left + width / 4).contains(&x) && (height / 3..height * 2 / 3).contains(&y);
    if boxed {
        [0.9 - 0.3 * v, 0.35 + 0.3 * u, 0.2]
    } else {
        [0.2 + 0.5 * u, 0.25 + 0.4 * v, 0.7 - 0.4 * u * v]
    }
}

/// BT.709, limited range, not rounded.
fn ycbcr([r, g, b]: [f32; 3]) -> [f32; 3] {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [
        16.0 + 219.0 * y,
        128.0 + 224.0 * (b - y) / 1.8556,
        128.0 + 224.0 * (r - y) / 1.5748,
    ]
}

/// Picture `n` in `format`, each plane as it lies on the card.
pub fn picture(format: PixelFormat, width: usize, height: usize, n: u64) -> Vec<Vec<u8>> {
    let pixels = (0..width * height).map(|i| colour(i % width, i / width, n, width, height));
    if format == PixelFormat::Rgba {
        // the last one is no part of the picture: whoever takes it for one is found out
        let bytes = pixels.flat_map(|c| {
            let [r, g, b] = c.map(|c| (c * 255.0).round() as u8);
            [r, g, b, 77]
        });
        return vec![bytes.collect()];
    }
    let all: Vec<_> = pixels.map(ycbcr).collect();
    let (across, down) = match format {
        PixelFormat::Yuv422 => (2, 1),
        PixelFormat::Yuv420 => (2, 2),
        _ => (1, 1),
    };
    let luma = all.iter().map(|p| p[0].round() as u8).collect();
    let mut chroma = Vec::new();
    for y in (0..height).step_by(down) {
        for x in (0..width).step_by(across) {
            for c in [1, 2] {
                let mut sum = 0.0;
                for at in 0..across * down {
                    sum += all[(y + at / across) * width + x + at % across][c];
                }
                chroma.push((sum / (across * down) as f32).round() as u8);
            }
        }
    }
    vec![luma, chroma]
}

/// Y, Cb and Cr of the picture a stream should show when `format` went in.
pub fn shown(
    format: PixelFormat,
    is_444: bool,
    width: usize,
    height: usize,
    n: u64,
) -> [Vec<u8>; 3] {
    let as_is = match format {
        PixelFormat::Rgba if is_444 => PixelFormat::Yuv444,
        PixelFormat::Rgba => PixelFormat::Yuv420,
        other => other,
    };
    let mut planes = picture(as_is, width, height, n);
    let mut chroma = planes.pop().expect("the colour");
    if format == PixelFormat::Yuv422 && is_444 {
        let samples = chroma.as_chunks::<2>().0.iter();
        chroma = samples.flat_map(|&[cb, cr]| [cb, cr, cb, cr]).collect();
    } else if format == PixelFormat::Yuv422 {
        let mean = |(a, b): (&u8, &u8)| (u16::from(*a) + u16::from(*b)).div_ceil(2) as u8;
        let pairs = chroma.chunks_exact(2 * width).map(|p| p.split_at(width));
        chroma = pairs.flat_map(|(a, b)| a.iter().zip(b).map(mean)).collect();
    }
    let every = |first: usize| chroma.iter().skip(first).step_by(2).copied().collect();
    let (cb, cr) = (every(0), every(1));
    [planes.pop().expect("Y"), cb, cr]
}

/// How near two planes are, in dB; above 40 the eye sees no difference.
pub fn psnr(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let square = |(a, b): (&u8, &u8)| (f64::from(*a) - f64::from(*b)).powi(2);
    let mean = a.iter().zip(b).map(square).sum::<f64>() / a.len() as f64;
    10.0 * (255.0 * 255.0 / mean.max(1e-6)).log10()
}
