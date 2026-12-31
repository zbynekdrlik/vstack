//! How a frame lands in the output's buffer (vstack#51): the buffer format chosen from the
//! primary plane's list, and the draws (BGRX/BGRA into XRGB8888, UYVY into UYVY/YUYV, BGRX/BGRA
//! converted into UYVY/YUYV), each a straight row copy at equal sizes, else nearest-neighbour
//! scaling. Pure and device-free: `kms` opens the card and calls these.

use crate::config::Part;
use drm::buffer::DrmFourcc;
use std::ops::Range;

/// The FourCCs a frame comes in. One with alpha is lent as the UYVY it begins with. It is BGRA from a
/// receiver of BGRX_BGRA (an RGB screen is among those it feeds) and from one of UYVY_BGRA (a source that
/// has to be converted, `pipeline::recv_options`).
pub const FOURCC_BGRX: u32 = u32::from_le_bytes(*b"BGRX");
pub const FOURCC_BGRA: u32 = u32::from_le_bytes(*b"BGRA");
pub const FOURCC_UYVY: u32 = u32::from_le_bytes(*b"UYVY");

/// The output buffers' pixel format (vstack#51). A packed 4:2:2 one moves half the bytes of
/// XRGB8888 through the draw and the scanout (4 MB instead of 8 MB per 1080p frame), and NDI's
/// codec decodes to UYVY itself, so the library converts nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutFormat {
    /// 4 bytes a pixel, the BGRX bytes as they come.
    Xrgb8888,
    /// U Y0 V Y1: NDI's own byte order.
    Uyvy,
    /// Y0 U Y1 V: UYVY with each byte pair swapped.
    Yuyv,
}

impl OutFormat {
    pub fn fourcc(self) -> DrmFourcc {
        match self {
            Self::Xrgb8888 => DrmFourcc::Xrgb8888,
            Self::Uyvy => DrmFourcc::Uyvy,
            Self::Yuyv => DrmFourcc::Yuyv,
        }
    }

    /// Bits a pixel, as a dumb buffer is created with.
    pub fn bpp(self) -> u32 {
        match self {
            Self::Xrgb8888 => 32,
            Self::Uyvy | Self::Yuyv => 16,
        }
    }

    /// The name the log and the status use (DRM's FourCC).
    pub fn name(self) -> &'static str {
        match self {
            Self::Xrgb8888 => "XRGB8888",
            Self::Uyvy => "UYVY",
            Self::Yuyv => "YUYV",
        }
    }

    /// Packed 4:2:2 YUV: the receiver then asks the library for UYVY.
    pub fn is_yuv(self) -> bool {
        self != Self::Xrgb8888
    }
}

/// The output format for a primary plane that lists `formats` (DRM FourCCs) at a mode `width`
/// pixels wide: UYVY when the plane takes it (NDI's own order, a straight copy), else YUYV (a
/// byte-swapping copy), else XRGB8888 as before. An odd width is always XRGB8888: a 4:2:2 row is
/// made of pixel pairs.
pub fn choose_format(formats: &[u32], width: usize) -> OutFormat {
    let has = |f: DrmFourcc| formats.contains(&(f as u32));
    if width % 2 == 1 {
        OutFormat::Xrgb8888
    } else if has(DrmFourcc::Uyvy) {
        OutFormat::Uyvy
    } else if has(DrmFourcc::Yuyv) {
        OutFormat::Yuyv
    } else {
        OutFormat::Xrgb8888
    }
}

/// The formats to try in turn for a chosen one: a YUV choice falls back to XRGB8888 when the
/// card refuses it anywhere (buffer, framebuffer, mode set).
pub fn format_attempts(chosen: OutFormat) -> Vec<OutFormat> {
    if chosen.is_yuv() {
        vec![chosen, OutFormat::Xrgb8888]
    } else {
        vec![chosen]
    }
}

/// How an output shows a [`Part`], to try in turn with the format (vstack#215): `true` = buffers
/// of the part's size, which the card makes large; then `false` = buffers of the mode's size, the
/// part made large by the processor. Without a part only the second. The format comes first: one
/// XRGB8888 screen has the source's every picture converted for all its screens.
pub fn output_attempts(chosen: OutFormat, part: bool) -> Vec<(OutFormat, bool)> {
    let ways: &[bool] = if part { &[true, false] } else { &[false] };
    format_attempts(chosen)
        .into_iter()
        .flat_map(|f| ways.iter().map(move |card| (f, *card)))
        .collect()
}

/// A frame in `fourcc` can be drawn into an `out` buffer: BGRX/BGRA into any (into YUV converted
/// per frame: a UYVY_BGRA receiver sends BGRA for a frame with alpha, which is dropped), UYVY
/// only into a YUV one (the receiver asks for UYVY only then).
pub fn drawable(fourcc: u32, out: OutFormat) -> bool {
    match fourcc {
        FOURCC_BGRX | FOURCC_BGRA => true,
        FOURCC_UYVY => out.is_yuv(),
        _ => false,
    }
}

/// The value of the enum named `want` among a property's `(value, name)` pairs.
pub fn enum_value<'a>(values: impl IntoIterator<Item = (u64, &'a str)>, want: &str) -> Option<u64> {
    values.into_iter().find(|(_, n)| *n == want).map(|(v, _)| v)
}

/// The plane colour properties set on a YUV output (vstack#51): NDI's HD UYVY is BT.709 limited
/// range (i915's own defaults, set so an earlier DRM master cannot leave others).
pub const YUV_PROPERTIES: [(&str, &str); 2] = [
    ("COLOR_ENCODING", "ITU-R BT.709 YCbCr"),
    ("COLOR_RANGE", "YCbCr limited range"),
];

/// A picture to draw: BGRX/BGRA (4 bytes a pixel) or UYVY (2), as its frame's FourCC says.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

impl Picture<'_> {
    /// The part `part` of a picture in `fourcc` (vstack#215): the same bytes, no copy. The whole
    /// picture when the part is not inside it.
    pub fn part(self, fourcc: u32, part: Option<Part>) -> Self {
        let Some(p) = part.filter(|p| p.within(self.width, self.height)) else {
            return self;
        };
        let bpp = if fourcc == FOURCC_UYVY { 2 } else { 4 };
        match self
            .data
            .get(p.y as usize * self.stride + p.x as usize * bpp..)
        {
            Some(data) => Self {
                data,
                width: p.width as usize,
                height: p.height as usize,
                stride: self.stride,
            },
            None => self,
        }
    }
}

/// Draw `src` over the whole `dst` (XRGB8888, `pitch` bytes a row): a straight row copy when the
/// sizes match, else nearest-neighbour scaling. NDI's BGRX bytes are XRGB8888 in memory, so no
/// pixel conversion. A picture too short for its claimed size draws nothing (returns false).
pub fn draw(src: Picture<'_>, dst: &mut [u8], width: usize, height: usize, pitch: usize) -> bool {
    draw_with(src, dst, width, height, pitch, &mut Vec::new())
}

/// [`draw`] with the scaling's column map kept in `xs` across calls: rebuilt only when the sizes
/// change, never allocated per frame.
pub fn draw_with(
    src: Picture<'_>,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    xs: &mut Vec<usize>,
) -> bool {
    draw_with_rows(src, dst, width, height, pitch, xs, 0..height)
}

/// [`draw_with`] over the output rows `rows` only (cut to the height): a paced draw fills a
/// buffer strip by strip (vstack#51). The checks are the whole picture's, whichever rows.
pub fn draw_with_rows(
    src: Picture<'_>,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    xs: &mut Vec<usize>,
    rows: Range<usize>,
) -> bool {
    let rows = rows.start.min(height)..rows.end.min(height);
    let row = src.width * 4;
    if src.width == 0
        || src.height == 0
        || src.stride < row
        || src.data.len() < src.stride * (src.height - 1) + row
        || pitch < width * 4
        || dst.len() < pitch * height
    {
        return false;
    }
    if src.width == width && src.height == height {
        for y in rows.clone() {
            dst[y * pitch..y * pitch + row]
                .copy_from_slice(&src.data[y * src.stride..y * src.stride + row]);
        }
        return true;
    }
    // The map is keyed by both widths: its first entry holds the source width it was built for.
    if xs.len() != width + 1 || xs[0] != src.width {
        xs.clear();
        xs.push(src.width);
        xs.extend((0..width).map(|x| x * src.width / width * 4));
    }
    for y in rows.clone() {
        let s = &src.data[(y * src.height / height) * src.stride..];
        let d = &mut dst[y * pitch..y * pitch + width * 4];
        for (px, &sx) in d.as_chunks_mut::<4>().0.iter_mut().zip(xs[1..].iter()) {
            px.copy_from_slice(&s[sx..sx + 4]);
        }
    }
    true
}

/// Draw a frame in `fourcc` over the whole `dst` of `out` format (`width` x `height`, `pitch`
/// bytes a row), scaled when the sizes differ; `maps` keeps the scaling's column maps. `false` =
/// nothing drawn (a frame shorter than its size claims, or one [`drawable`] refuses).
#[allow(clippy::too_many_arguments)]
pub fn draw_frame(
    fourcc: u32,
    src: Picture<'_>,
    out: OutFormat,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    maps: &mut ColumnMaps,
) -> bool {
    draw_frame_rows(fourcc, src, out, dst, width, height, pitch, maps, 0..height)
}

/// [`draw_frame`] over the output rows `rows` only (vstack#51: the paced draw's strips).
#[allow(clippy::too_many_arguments)]
pub fn draw_frame_rows(
    fourcc: u32,
    src: Picture<'_>,
    out: OutFormat,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    maps: &mut ColumnMaps,
    rows: Range<usize>,
) -> bool {
    let swap = out == OutFormat::Yuyv;
    match (fourcc, out) {
        (FOURCC_BGRX | FOURCC_BGRA, OutFormat::Xrgb8888) => {
            draw_with_rows(src, dst, width, height, pitch, &mut maps.rgb, rows)
        }
        (FOURCC_UYVY, OutFormat::Uyvy | OutFormat::Yuyv) => draw_packed_scratch(
            src,
            dst,
            width,
            height,
            pitch,
            swap,
            &mut maps.yuv,
            &mut maps.row,
            rows,
        ),
        (FOURCC_BGRX | FOURCC_BGRA, OutFormat::Uyvy | OutFormat::Yuyv) => {
            draw_rgb_as_yuv_rows(src, dst, width, height, pitch, swap, &mut maps.yuv, rows)
        }
        _ => false,
    }
}

/// The scaling's column maps, kept across frames: [`draw_with`]'s and the YUV draws' (keyed by
/// kind, so a source alternating UYVY and BGRA frames rebuilds only on a change).
#[derive(Debug, Default)]
pub struct ColumnMaps {
    pub rgb: Vec<usize>,
    pub yuv: Vec<usize>,
    /// The scaled UYVY draw's row, built once per source row ([`draw_packed_scratch`]).
    pub row: Vec<u8>,
}

/// `src`'s rows and `dst` fit their claimed sizes, for `bpp` source and `dst_bpp` output bytes a
/// pixel (a 4:2:2 source row is read in whole macropixels, so it needs at least two pixels).
fn fits(
    src: &Picture<'_>,
    bpp: usize,
    dst: &[u8],
    width: usize,
    height: usize,
    pitch: usize,
    dst_bpp: usize,
) -> bool {
    let row = src.width * bpp;
    src.width >= if bpp == 2 { 2 } else { 1 }
        && src.height > 0
        && src.stride >= row
        && src.data.len() >= src.stride * (src.height - 1) + row
        && width > 0
        && height > 0
        && pitch >= width * dst_bpp
        && dst.len() >= pitch * height
}

/// A column map keyed by `(kind, source width, output width)` in its first three entries, built
/// by `build` (one entry list per output pixel pair) only when the key changes.
fn column_map(
    xs: &mut Vec<usize>,
    key: [usize; 3],
    build: impl FnOnce(&mut Vec<usize>),
) -> &[usize] {
    if xs.get(..3) != Some(&key[..]) {
        xs.clear();
        xs.extend(key);
        build(xs);
    }
    &xs[3..]
}

/// UYVY pixel `x`'s luma byte within its row.
fn luma_at(x: usize) -> usize {
    (x / 2) * 4 + 1 + 2 * (x % 2)
}

/// Swap each byte pair of a 4-byte UYVY group into YUYV (U Y0 V Y1 -> Y0 U Y1 V).
fn swap_pairs(g: u32) -> u32 {
    ((g & 0x00ff_00ff) << 8) | ((g >> 8) & 0x00ff_00ff)
}

/// Draw a UYVY `src` over a UYVY (`swap` false) or YUYV (`swap` true) `dst` of an even `width`:
/// a row copy when the sizes match, else nearest-neighbour scaling per output pixel PAIR: each
/// pixel's luma from its own source column, the pair's chroma from the first one's macropixel
/// (clamped to the last whole one, so an odd source width never reads past its row).
pub fn draw_packed(
    src: Picture<'_>,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    swap: bool,
    xs: &mut Vec<usize>,
) -> bool {
    draw_packed_scratch(
        src,
        dst,
        width,
        height,
        pitch,
        swap,
        xs,
        &mut Vec::new(),
        0..height,
    )
}

/// [`draw_packed`] over the output rows `rows` only (cut to the height; vstack#51), with the
/// scaled row built in `row`, kept across calls (vstack#51: no
/// allocation per frame). The output is byte for byte the per-pair nearest-neighbour draw; it
/// only gets there with less work (STRIH-PP's scaled draw cost 13-14 ms p99 a frame on cam1):
/// - the same width (any height) maps each pair to its own macropixel: a row copy of the
///   source row each output row maps to (the pair swap for YUYV), no column map;
/// - else each source row is scaled ONCE into `row` (cached memory) and copied out whole, so an
///   output row that maps to the same source row as the one before it in this call (an
///   upscale repeats rows) is only a copy. The destination is a write-combined dumb buffer on a
///   box: it is never read back, and the copy writes it in wide sequential stores.
#[allow(clippy::too_many_arguments)]
pub fn draw_packed_scratch(
    src: Picture<'_>,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    swap: bool,
    xs: &mut Vec<usize>,
    row: &mut Vec<u8>,
    rows: Range<usize>,
) -> bool {
    let rows = rows.start.min(height)..rows.end.min(height);
    if width % 2 == 1 || !fits(&src, 2, dst, width, height, pitch, 2) {
        return false;
    }
    let out_row = width * 2;
    // the source row output row `y` maps to (nearest neighbour), by its index
    let source_y = |y: usize| y * src.height / height;
    let source_row = |sy: usize| &src.data[sy * src.stride..sy * src.stride + src.width * 2];
    if src.width == width {
        for y in rows {
            copy_packed(
                source_row(source_y(y)),
                &mut dst[y * pitch..y * pitch + out_row],
                swap,
            );
        }
        return true;
    }
    let pairs = width / 2;
    let last_macro = src.width / 2 - 1;
    let map = column_map(xs, [1, src.width, width], |m| {
        for p in 0..pairs {
            let (x0, x1) = (2 * p * src.width / width, (2 * p + 1) * src.width / width);
            m.extend([(x0 / 2).min(last_macro) * 4, luma_at(x0), luma_at(x1)]);
        }
    });
    row.resize(out_row, 0);
    let mut built = None;
    for y in rows {
        let sy = source_y(y);
        if built != Some(sy) {
            if swap {
                scale_row::<true>(source_row(sy), map, row);
            } else {
                scale_row::<false>(source_row(sy), map, row);
            }
            built = Some(sy);
        }
        dst[y * pitch..y * pitch + out_row].copy_from_slice(row);
    }
    true
}

/// One UYVY row `s` onto `d` of the same length: copied, or each byte pair swapped into YUYV.
fn copy_packed(s: &[u8], d: &mut [u8], swap: bool) {
    if swap {
        for (o, i) in d
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(s.as_chunks::<4>().0)
        {
            *o = swap_pairs(u32::from_le_bytes(*i)).to_le_bytes();
        }
    } else {
        d.copy_from_slice(s);
    }
}

/// One source row `s` scaled into `row` through the column `map` (three entries a pair: the
/// macropixel, each pixel's luma), as UYVY, or YUYV when `SWAP`.
fn scale_row<const SWAP: bool>(s: &[u8], map: &[usize], row: &mut [u8]) {
    for (px, m) in row
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(map.as_chunks::<3>().0)
    {
        let (u, v, y0, y1) = (s[m[0]], s[m[0] + 2], s[m[1]], s[m[2]]);
        *px = if SWAP { [y0, u, y1, v] } else { [u, y0, v, y1] };
    }
}

/// BT.709 limited-range luma of a BGRX/BGRA pixel (8-bit, x256 integer coefficients).
fn luma709(p: &[u8; 4]) -> u8 {
    let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
    (16 + ((47 * r + 157 * g + 16 * b + 128) >> 8)) as u8
}

/// BT.709 limited-range (U, V) of the average of two BGRX/BGRA pixels.
fn chroma709(a: &[u8; 4], b: &[u8; 4]) -> (u8, u8) {
    let avg = |i: usize| (a[i] as i32 + b[i] as i32 + 1) / 2;
    let (b, g, r) = (avg(0), avg(1), avg(2));
    let u = 128 + ((-26 * r - 86 * g + 112 * b + 128) >> 8);
    let v = 128 + ((112 * r - 102 * g - 10 * b + 128) >> 8);
    (u.clamp(16, 240) as u8, v.clamp(16, 240) as u8)
}

/// Draw a BGRX/BGRA `src` over a UYVY (`swap` false) or YUYV (`swap` true) `dst` of an even
/// `width`, converted per frame (BT.709 limited range, the pair's chroma averaged, alpha
/// dropped) and nearest-neighbour scaled: a UYVY_BGRA receiver sends BGRA for a frame with
/// alpha, which must still show.
pub fn draw_rgb_as_yuv(
    src: Picture<'_>,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    swap: bool,
    xs: &mut Vec<usize>,
) -> bool {
    draw_rgb_as_yuv_rows(src, dst, width, height, pitch, swap, xs, 0..height)
}

/// [`draw_rgb_as_yuv`] over the output rows `rows` only (cut to the height; vstack#51).
#[allow(clippy::too_many_arguments)]
pub fn draw_rgb_as_yuv_rows(
    src: Picture<'_>,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    swap: bool,
    xs: &mut Vec<usize>,
    rows: Range<usize>,
) -> bool {
    let rows = rows.start.min(height)..rows.end.min(height);
    if width % 2 == 1 || !fits(&src, 4, dst, width, height, pitch, 2) {
        return false;
    }
    let pack = |a: &[u8; 4], b: &[u8; 4]| {
        let (y0, y1) = (luma709(a), luma709(b));
        let (u, v) = chroma709(a, b);
        if swap {
            [y0, u, y1, v]
        } else {
            [u, y0, v, y1]
        }
    };
    if src.width == width && src.height == height {
        // the same size: pixel pairs straight from each row (no column map)
        for y in rows.clone() {
            let s = &src.data[y * src.stride..y * src.stride + width * 4];
            let d = &mut dst[y * pitch..y * pitch + width * 2];
            for (px, ab) in d
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(s.as_chunks::<8>().0)
            {
                let (a, b) = ab.split_at(4);
                *px = pack(a.try_into().unwrap(), b.try_into().unwrap());
            }
        }
        return true;
    }
    let map = column_map(xs, [2, src.width, width], |m| {
        for p in 0..width / 2 {
            m.extend([
                2 * p * src.width / width * 4,
                (2 * p + 1) * src.width / width * 4,
            ]);
        }
    });
    let px4 = |s: &[u8], at: usize| -> [u8; 4] { s[at..at + 4].try_into().unwrap() };
    for y in rows.clone() {
        let s = &src.data[(y * src.height / height) * src.stride..];
        let d = &mut dst[y * pitch..y * pitch + width * 2];
        for (px, m) in d
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(map.as_chunks::<2>().0)
        {
            *px = pack(&px4(s, m[0]), &px4(s, m[1]));
        }
    }
    true
}

/// Clear a buffer to black in `format`: zero for XRGB8888, Y 16 / U V 128 for packed YUV.
pub fn clear(buf: &mut [u8], format: OutFormat) {
    match format {
        OutFormat::Xrgb8888 => buf.fill(0),
        OutFormat::Uyvy => {
            for g in buf.as_chunks_mut::<4>().0 {
                *g = [128, 16, 128, 16];
            }
        }
        OutFormat::Yuyv => {
            for g in buf.as_chunks_mut::<4>().0 {
                *g = [16, 128, 16, 128];
            }
        }
    }
}

#[cfg(test)]
#[path = "draw_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "draw_scaled_tests.rs"]
mod scaled_tests;
