//! vstack#51: the faster scaled UYVY draw against the v1.9.1 one it replaced, byte for byte.

use super::*;

fn pic(data: &[u8], width: usize, height: usize, stride: usize) -> Picture<'_> {
    Picture {
        data,
        width,
        height,
        stride,
    }
}

/// The scaled UYVY draw as it was up to v1.9.1 (vstack#51), kept as the reference the faster
/// one must match byte for byte: per output row, per pixel pair through the column map.
#[allow(clippy::too_many_arguments)]
fn old_draw_packed_rows(
    src: Picture<'_>,
    dst: &mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    swap: bool,
    rows: Range<usize>,
) -> bool {
    let rows = rows.start.min(height)..rows.end.min(height);
    if width % 2 == 1 || !fits(&src, 2, dst, width, height, pitch, 2) {
        return false;
    }
    if src.width == width && src.height == height {
        for y in rows {
            let s = &src.data[y * src.stride..y * src.stride + width * 2];
            let d = &mut dst[y * pitch..y * pitch + width * 2];
            for (o, i) in d
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(s.as_chunks::<4>().0)
            {
                *o = if swap {
                    swap_pairs(u32::from_le_bytes(*i)).to_le_bytes()
                } else {
                    *i
                };
            }
        }
        return true;
    }
    let last_macro = src.width / 2 - 1;
    let mut map = Vec::new();
    for p in 0..width / 2 {
        let (x0, x1) = (2 * p * src.width / width, (2 * p + 1) * src.width / width);
        map.extend([(x0 / 2).min(last_macro) * 4, luma_at(x0), luma_at(x1)]);
    }
    for y in rows {
        let s = &src.data[(y * src.height / height) * src.stride..];
        let d = &mut dst[y * pitch..y * pitch + width * 2];
        for (px, m) in d
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(map.as_chunks::<3>().0)
        {
            let (u, v, y0, y1) = (s[m[0]], s[m[0] + 2], s[m[1]], s[m[2]]);
            *px = if swap { [y0, u, y1, v] } else { [u, y0, v, y1] };
        }
    }
    true
}

/// vstack#51: the faster scaled UYVY draw (row copy at the same width, each source row scaled
/// once) puts on screen exactly what the old per-pair draw did: byte for byte, the padding
/// past each row and the rows outside the range untouched, for up- and downscales, odd source
/// widths, UYVY and YUYV, whole frames, strips and odd row ranges, with the maps and the
/// scratch row reused across frames of other sizes.
#[test]
fn the_faster_scaled_draw_is_the_old_draw_byte_for_byte() {
    let sizes = [
        (16usize, 9usize),
        (10, 7),
        (9, 5),
        (7, 13),
        (32, 18),
        (16, 4),
        (16, 27),
        (2, 1),
        (3, 2),
        (40, 9),
    ];
    let ranges = [0..9, 0..2, 2..5, 5..9, 3..4, 7..20, 9..12, 4..4];
    let (w, h) = (16usize, 9usize);
    let pitch = w * 2 + 6;
    // one set of maps across every case: a size change must rebuild what it needs
    let mut maps = ColumnMaps::default();
    for round in 0..2 {
        for &(sw, sh) in &sizes {
            let stride = sw * 2 + 4;
            let data: Vec<u8> = (0..stride * sh)
                .map(|i| (i * 13 + 5 + round) as u8)
                .collect();
            let src = pic(&data, sw, sh, stride);
            for out in [OutFormat::Uyvy, OutFormat::Yuyv] {
                let swap = out == OutFormat::Yuyv;
                for rows in ranges.clone() {
                    let mut old = vec![0xA5u8; pitch * h + 3];
                    let mut new = old.clone();
                    let want = old_draw_packed_rows(src, &mut old, w, h, pitch, swap, rows.clone());
                    let got = draw_frame_rows(
                        FOURCC_UYVY,
                        src,
                        out,
                        &mut new,
                        w,
                        h,
                        pitch,
                        &mut maps,
                        rows.clone(),
                    );
                    assert!(want, "{sw}x{sh}");
                    assert_eq!(got, want, "{sw}x{sh} {out:?} {rows:?}");
                    assert_eq!(new, old, "{sw}x{sh} {out:?} {rows:?} round {round}");
                }
            }
        }
    }
    // the 1080p sizes a box sees, whole frames and the paced draw's strips
    let (w, h) = (1920usize, 1080usize);
    for (sw, sh) in [
        (1280usize, 720usize),
        (720, 576),
        (1920, 1200),
        (3840, 2160),
        (1919, 1081),
    ] {
        let data: Vec<u8> = (0..sw * 2 * sh).map(|i| (i * 7 + i / 4093) as u8).collect();
        let src = pic(&data, sw, sh, sw * 2);
        for out in [OutFormat::Uyvy, OutFormat::Yuyv] {
            let swap = out == OutFormat::Yuyv;
            let mut old = vec![0u8; w * 2 * h];
            assert!(old_draw_packed_rows(src, &mut old, w, h, w * 2, swap, 0..h));
            let mut new = vec![0u8; w * 2 * h];
            for rows in crate::present::strips(h) {
                assert!(draw_frame_rows(
                    FOURCC_UYVY,
                    src,
                    out,
                    &mut new,
                    w,
                    h,
                    w * 2,
                    &mut maps,
                    rows
                ));
            }
            assert!(new == old, "{sw}x{sh} {out:?}");
        }
    }
}

/// vstack#51: the whole-frame [`draw_packed`] (no kept scratch row) draws what the old draw
/// did.
#[test]
fn draw_packed_without_kept_scratch_draws_the_same() {
    let (w, h) = (16usize, 9usize);
    for (sw, sh) in [(10usize, 7usize), (16, 4), (32, 18)] {
        let data: Vec<u8> = (0..sw * 2 * sh).map(|i| (i * 11 + 1) as u8).collect();
        let src = pic(&data, sw, sh, sw * 2);
        let mut want = vec![0u8; w * 2 * h];
        assert!(old_draw_packed_rows(
            src,
            &mut want,
            w,
            h,
            w * 2,
            true,
            0..h
        ));
        let mut got = vec![0u8; w * 2 * h];
        assert!(draw_packed(
            src,
            &mut got,
            w,
            h,
            w * 2,
            true,
            &mut Vec::new()
        ));
        assert_eq!(got, want, "{sw}x{sh}");
    }
}
