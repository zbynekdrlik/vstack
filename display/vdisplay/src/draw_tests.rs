use super::*;

const UYVY: u32 = DrmFourcc::Uyvy as u32;
const YUYV: u32 = DrmFourcc::Yuyv as u32;
const XRGB: u32 = DrmFourcc::Xrgb8888 as u32;
const NV12: u32 = DrmFourcc::Nv12 as u32;

/// A UYVY picture `w` x `h` (`stride` bytes a row, padding 0xEE) where every byte names its
/// place: U = 0x40 + macropixel, Y = pixel x, V = 0x80 + macropixel, all + 0x10 per row
/// (an odd width's half macropixel leaves its chroma bytes at the padding's 0xEE).
fn uyvy(w: usize, h: usize, stride: usize) -> Vec<u8> {
    let mut v = vec![0xEE; stride * h];
    for y in 0..h {
        let row = &mut v[y * stride..];
        for x in 0..w {
            let m = x / 2;
            row[luma_at(x)] = (x + 0x10 * y) as u8;
            // an odd width's last pixel has half a macropixel: no chroma bytes in its row
            if m * 4 + 3 < w * 2 {
                row[m * 4] = (0x40 + m + 0x10 * y) as u8;
                row[m * 4 + 2] = (0x80 + m + 0x10 * y) as u8;
            }
        }
    }
    v
}

fn pic(data: &[u8], width: usize, height: usize, stride: usize) -> Picture<'_> {
    Picture {
        data,
        width,
        height,
        stride,
    }
}

/// The 4-byte group of pixel pair `p` in row `y`.
fn pair(buf: &[u8], pitch: usize, p: usize, y: usize) -> [u8; 4] {
    buf[y * pitch + p * 4..y * pitch + p * 4 + 4]
        .try_into()
        .unwrap()
}

#[test]
fn uyvy_is_chosen_when_the_plane_takes_it_then_yuyv_then_xrgb() {
    assert_eq!(choose_format(&[XRGB, YUYV, UYVY], 1920), OutFormat::Uyvy);
    assert_eq!(choose_format(&[UYVY], 1920), OutFormat::Uyvy);
    assert_eq!(choose_format(&[XRGB, YUYV], 1920), OutFormat::Yuyv);
    assert_eq!(choose_format(&[XRGB, NV12], 1920), OutFormat::Xrgb8888);
    assert_eq!(choose_format(&[], 1920), OutFormat::Xrgb8888);
    // a 4:2:2 row is pixel pairs: an odd mode width keeps XRGB8888
    assert_eq!(choose_format(&[UYVY, YUYV], 1921), OutFormat::Xrgb8888);
    assert_eq!(choose_format(&[UYVY], 2), OutFormat::Uyvy);
}

#[test]
fn a_yuv_choice_falls_back_to_xrgb_and_xrgb_has_no_other() {
    assert_eq!(
        format_attempts(OutFormat::Uyvy),
        [OutFormat::Uyvy, OutFormat::Xrgb8888]
    );
    assert_eq!(
        format_attempts(OutFormat::Yuyv),
        [OutFormat::Yuyv, OutFormat::Xrgb8888]
    );
    assert_eq!(format_attempts(OutFormat::Xrgb8888), [OutFormat::Xrgb8888]);
}

#[test]
fn each_format_names_its_drm_fourcc_and_size() {
    for (f, fourcc, bpp, name, yuv) in [
        (
            OutFormat::Xrgb8888,
            DrmFourcc::Xrgb8888,
            32,
            "XRGB8888",
            false,
        ),
        (OutFormat::Uyvy, DrmFourcc::Uyvy, 16, "UYVY", true),
        (OutFormat::Yuyv, DrmFourcc::Yuyv, 16, "YUYV", true),
    ] {
        assert_eq!(
            (f.fourcc(), f.bpp(), f.name(), f.is_yuv()),
            (fourcc, bpp, name, yuv)
        );
    }
}

#[test]
fn rgb_frames_draw_anywhere_and_uyvy_only_on_a_yuv_output() {
    for out in [OutFormat::Xrgb8888, OutFormat::Uyvy, OutFormat::Yuyv] {
        assert!(drawable(FOURCC_BGRX, out), "{out:?}");
        assert!(drawable(FOURCC_BGRA, out), "{out:?}");
        assert_eq!(drawable(FOURCC_UYVY, out), out.is_yuv(), "{out:?}");
        for other in [*b"RGBA", *b"NV12", *b"YUYV", [0; 4]] {
            assert!(!drawable(u32::from_le_bytes(other), out), "{other:?}");
        }
    }
    assert_eq!(FOURCC_UYVY, u32::from_le_bytes(*b"UYVY"));
    assert_eq!(FOURCC_BGRX, u32::from_le_bytes(*b"BGRX"));
    assert_eq!(FOURCC_BGRA, u32::from_le_bytes(*b"BGRA"));
}

#[test]
fn an_enum_is_found_by_its_exact_name() {
    let values = [(0, "ITU-R BT.601 YCbCr"), (1, "ITU-R BT.709 YCbCr")];
    assert_eq!(enum_value(values, "ITU-R BT.709 YCbCr"), Some(1));
    assert_eq!(enum_value(values, "ITU-R BT.601 YCbCr"), Some(0));
    assert_eq!(enum_value(values, "ITU-R BT.709"), None);
    assert_eq!(
        YUV_PROPERTIES,
        [
            ("COLOR_ENCODING", "ITU-R BT.709 YCbCr"),
            ("COLOR_RANGE", "YCbCr limited range")
        ]
    );
}

#[test]
fn a_cleared_buffer_is_black_in_its_format() {
    let mut b = vec![0xAA; 12];
    clear(&mut b, OutFormat::Uyvy);
    assert_eq!(b, [128, 16, 128, 16].repeat(3));
    clear(&mut b, OutFormat::Yuyv);
    assert_eq!(b, [16, 128, 16, 128].repeat(3));
    clear(&mut b, OutFormat::Xrgb8888);
    assert_eq!(b, [0; 12]);
}

#[test]
fn uyvy_at_the_same_size_is_copied_row_by_row_and_swapped_for_yuyv() {
    // stride 12 for a 4-pixel row of 8 bytes: the padding is never copied
    let src = uyvy(4, 2, 12);
    let mut dst = vec![0u8; 10 * 2];
    let mut xs = Vec::new();
    assert!(draw_packed(
        pic(&src, 4, 2, 12),
        &mut dst,
        4,
        2,
        10,
        false,
        &mut xs
    ));
    for y in 0..2 {
        assert_eq!(dst[y * 10..y * 10 + 8], src[y * 12..y * 12 + 8], "row {y}");
        assert_eq!(
            dst[y * 10 + 8..y * 10 + 10],
            [0, 0],
            "pitch padding untouched"
        );
    }
    let mut dst = vec![0u8; 8 * 2];
    assert!(draw_packed(
        pic(&src, 4, 2, 12),
        &mut dst,
        4,
        2,
        8,
        true,
        &mut xs
    ));
    // row 1: U 0x50 Y0 0x10 V 0x90 Y1 0x11 -> Y0 U Y1 V
    assert_eq!(pair(&dst, 8, 0, 1), [0x10, 0x50, 0x11, 0x90]);
    assert_eq!(pair(&dst, 8, 1, 0), [0x02, 0x41, 0x03, 0x81]);
    assert_eq!(swap_pairs(0x4433_2211), 0x3344_1122);
}

#[test]
fn uyvy_scaled_keeps_each_pairs_chroma_from_one_macropixel() {
    // 4 x 2 up to 8 x 4: output pair p shows source pixel p twice, with the chroma of the
    // macropixel that pixel lies in
    let src = uyvy(4, 2, 8);
    let mut dst = vec![0u8; 16 * 4];
    let mut xs = Vec::new();
    assert!(draw_packed(
        pic(&src, 4, 2, 8),
        &mut dst,
        8,
        4,
        16,
        false,
        &mut xs
    ));
    for y in 0..4 {
        let r = 0x10 * (y / 2) as u8;
        for p in 0..4u8 {
            let m = p / 2;
            assert_eq!(
                pair(&dst, 16, p as usize, y),
                [0x40 + m + r, p + r, 0x80 + m + r, p + r],
                "pair {p} row {y}"
            );
        }
    }
    // 8 x 1 down to 4 x 1: pair p = source pixels 4p and 4p + 2
    let src = uyvy(8, 1, 16);
    let mut dst = vec![0u8; 8];
    assert!(draw_packed(
        pic(&src, 8, 1, 16),
        &mut dst,
        4,
        1,
        8,
        true,
        &mut xs
    ));
    // pair 0: pixels 0 and 2 (macropixel 0); pair 1: pixels 4 and 6 (macropixel 2)
    assert_eq!(pair(&dst, 8, 0, 0), [0, 0x40, 2, 0x80]);
    assert_eq!(pair(&dst, 8, 1, 0), [4, 0x42, 6, 0x82]);
}

#[test]
fn an_odd_source_width_never_reads_past_its_row() {
    // 5 pixels in exactly 10 bytes: the last pixel has half a macropixel, so its chroma comes
    // from the last whole one (1); every read stays inside the 10 bytes
    let src = uyvy(5, 1, 10);
    assert_eq!(src.len(), 10);
    let mut dst = vec![0u8; 20];
    let mut xs = Vec::new();
    assert!(draw_packed(
        pic(&src, 5, 1, 10),
        &mut dst,
        10,
        1,
        20,
        false,
        &mut xs
    ));
    // pair p: pixels 2p*5/10 = p and (2p+1)*5/10 = p
    for p in 0..5u8 {
        let m = (p / 2).min(1);
        assert_eq!(
            pair(&dst, 20, p as usize, 0),
            [0x40 + m, p, 0x80 + m, p],
            "pair {p}"
        );
    }
    // 3 pixels into 2: pair 0 = pixels 0 and 1
    let src = uyvy(3, 1, 6);
    let mut dst = vec![0u8; 4];
    assert!(draw_packed(
        pic(&src, 3, 1, 6),
        &mut dst,
        2,
        1,
        4,
        false,
        &mut xs
    ));
    assert_eq!(dst, [0x40, 0, 0x80, 1]);
    // one pixel is no macropixel at all
    let one = [0u8; 4];
    assert!(!draw_packed(
        pic(&one, 1, 1, 4),
        &mut dst,
        2,
        1,
        4,
        false,
        &mut xs
    ));
}

#[test]
fn a_packed_draw_refuses_what_does_not_fit() {
    let src = uyvy(4, 2, 8);
    let mut xs = Vec::new();
    let mut dst = vec![7u8; 8 * 2];
    let cases: [(Picture<'_>, usize, usize, usize, usize); 8] = [
        // an odd output width
        (pic(&src, 4, 2, 8), 3, 2, 8, 16),
        // a row wider than its stride
        (pic(&src, 4, 2, 6), 4, 2, 8, 16),
        // data shorter than the rows claim
        (pic(&src[..15], 4, 2, 8), 4, 2, 8, 16),
        // a pitch narrower than the row
        (pic(&src, 4, 2, 8), 4, 2, 7, 16),
        // a buffer shorter than pitch x height
        (pic(&src, 4, 2, 8), 4, 2, 8, 15),
        (pic(&src, 4, 0, 8), 4, 2, 8, 16),
        (pic(&src, 4, 2, 8), 0, 2, 8, 16),
        (pic(&src, 4, 2, 8), 4, 0, 8, 16),
    ];
    for (i, (p, w, h, pitch, len)) in cases.into_iter().enumerate() {
        assert!(
            !draw_packed(p, &mut dst[..len], w, h, pitch, false, &mut xs),
            "case {i}"
        );
        assert!(
            !draw_rgb_as_yuv(
                Picture {
                    data: p.data,
                    width: p.width / 2,
                    height: p.height,
                    stride: p.stride
                },
                &mut dst[..len],
                w,
                h,
                pitch,
                false,
                &mut xs
            ),
            "case {i} (rgb)"
        );
    }
    assert_eq!(dst, [7; 16], "nothing drawn");
    // the exact fit draws
    assert!(draw_packed(
        pic(&src[..16], 4, 2, 8),
        &mut dst,
        4,
        2,
        8,
        false,
        &mut xs
    ));
}

/// BT.709 limited range, by the floating-point definition.
fn reference(b: u8, g: u8, r: u8) -> (f64, f64, f64) {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    (
        16.0 + 219.0 * y,
        128.0 + 224.0 * (b - y) / 1.8556,
        128.0 + 224.0 * (r - y) / 1.5748,
    )
}

#[test]
fn rgb_converts_to_bt709_limited_range_within_one_step() {
    for (b, g, r) in [
        (0, 0, 0),
        (255, 255, 255),
        (0, 0, 255),
        (0, 255, 0),
        (255, 0, 0),
        (128, 128, 128),
        (30, 200, 90),
        (250, 10, 120),
    ] {
        let p = [b, g, r, 0];
        let (y, u, v) = reference(b, g, r);
        let (cu, cv) = chroma709(&p, &p);
        let got = (luma709(&p) as f64, cu as f64, cv as f64);
        assert!(
            (got.0 - y).abs() <= 1.0 && (got.1 - u).abs() <= 1.0 && (got.2 - v).abs() <= 1.0,
            "{:?}: {got:?} vs {:?}",
            (b, g, r),
            (y, u, v)
        );
    }
    // the ends of the range exactly: black, white and grey carry no chroma
    assert_eq!(luma709(&[0, 0, 0, 0]), 16);
    assert_eq!(luma709(&[255, 255, 255, 0]), 235);
    assert_eq!(chroma709(&[255; 4], &[255; 4]), (128, 128));
    assert_eq!(chroma709(&[0; 4], &[0; 4]), (128, 128));
    assert_eq!(chroma709(&[77, 77, 77, 9], &[77, 77, 77, 9]), (128, 128));
    // a pair's chroma is the average of its two pixels (blue next to yellow is grey)
    assert_eq!(chroma709(&[255, 0, 0, 0], &[0, 255, 255, 0]), (128, 128));
    // pure blue / red hit the chroma ceiling, never past it
    assert_eq!(chroma709(&[255, 0, 0, 0], &[255, 0, 0, 0]).0, 240);
    assert_eq!(chroma709(&[0, 0, 255, 0], &[0, 0, 255, 0]).1, 240);
}

#[test]
fn rgb_frames_draw_into_uyvy_and_yuyv_with_alpha_dropped() {
    // two pixels: red, then blue, with alpha 0 (a key signal's frame)
    let src = [0, 0, 255, 0, 255, 0, 0, 0];
    let (red, blue) = ([0, 0, 255, 0], [255, 0, 0, 0]);
    let (yr, yb) = (luma709(&red), luma709(&blue));
    let (u, v) = chroma709(&red, &blue);
    let mut dst = [0u8; 4];
    let mut xs = Vec::new();
    assert!(draw_rgb_as_yuv(
        pic(&src, 2, 1, 8),
        &mut dst,
        2,
        1,
        4,
        false,
        &mut xs
    ));
    assert_eq!(dst, [u, yr, v, yb]);
    assert!(draw_rgb_as_yuv(
        pic(&src, 2, 1, 8),
        &mut dst,
        2,
        1,
        4,
        true,
        &mut xs
    ));
    assert_eq!(dst, [yr, u, yb, v]);
    // alpha changes nothing
    let opaque = [0, 0, 255, 255, 255, 0, 0, 255];
    let mut d2 = [0u8; 4];
    assert!(draw_rgb_as_yuv(
        pic(&opaque, 2, 1, 8),
        &mut d2,
        2,
        1,
        4,
        true,
        &mut xs
    ));
    assert_eq!(d2, dst);
}

#[test]
fn rgb_frames_scale_into_yuv_by_pixel_pairs() {
    // 2 x 1 (red, blue) up to 4 x 2: pair 0 = red twice, pair 1 = blue twice, both rows
    let src = [0, 0, 255, 0, 255, 0, 0, 0, 0xEE, 0xEE];
    let red = [0, 0, 255, 0];
    let blue = [255, 0, 0, 0];
    let mut dst = vec![0u8; 8 * 2];
    let mut xs = Vec::new();
    assert!(draw_rgb_as_yuv(
        pic(&src, 2, 1, 10),
        &mut dst,
        4,
        2,
        8,
        false,
        &mut xs
    ));
    let (ur, vr) = chroma709(&red, &red);
    let (ub, vb) = chroma709(&blue, &blue);
    for y in 0..2 {
        assert_eq!(pair(&dst, 8, 0, y), [ur, luma709(&red), vr, luma709(&red)]);
        assert_eq!(
            pair(&dst, 8, 1, y),
            [ub, luma709(&blue), vb, luma709(&blue)]
        );
    }
    // 4 x 1 down to 2 x 1: pixels 0 and 2
    let src = [0, 0, 255, 0, 9, 9, 9, 0, 255, 0, 0, 0, 9, 9, 9, 0];
    let mut dst = [0u8; 4];
    assert!(draw_rgb_as_yuv(
        pic(&src, 4, 1, 16),
        &mut dst,
        2,
        1,
        4,
        false,
        &mut xs
    ));
    let (u, v) = chroma709(&red, &blue);
    assert_eq!(dst, [u, luma709(&red), v, luma709(&blue)]);
}

#[test]
fn the_yuv_column_map_is_rebuilt_for_another_kind_or_size() {
    let mut xs = Vec::new();
    let src = uyvy(4, 1, 8);
    let mut dst = vec![0u8; 16];
    assert!(draw_packed(
        pic(&src, 4, 1, 8),
        &mut dst,
        8,
        1,
        16,
        false,
        &mut xs
    ));
    assert_eq!(xs[..3], [1, 4, 8]);
    // kept: a poisoned entry stays (the map is not rebuilt for the same key)
    let kept = xs.clone();
    assert!(draw_packed(
        pic(&src, 4, 1, 8),
        &mut dst,
        8,
        1,
        16,
        false,
        &mut xs
    ));
    assert_eq!(xs, kept);
    // an RGB frame of the same width on the same map: its own map, right pixels
    let rgb: Vec<u8> = (0..4).flat_map(|i| [i * 60, 0, 0, 0]).collect();
    let mut d2 = vec![0u8; 16];
    assert!(draw_rgb_as_yuv(
        pic(&rgb, 4, 1, 16),
        &mut d2,
        8,
        1,
        16,
        false,
        &mut xs
    ));
    assert_eq!(xs[..3], [2, 4, 8]);
    for p in 0..4 {
        let px = [p as u8 * 60, 0, 0, 0];
        let (u, v) = chroma709(&px, &px);
        assert_eq!(pair(&d2, 16, p, 0), [u, luma709(&px), v, luma709(&px)]);
    }
    // a new source width rebuilds
    let src6 = uyvy(6, 1, 12);
    assert!(draw_packed(
        pic(&src6, 6, 1, 12),
        &mut dst,
        8,
        1,
        16,
        false,
        &mut xs
    ));
    assert_eq!(xs[..3], [1, 6, 8]);
    // a new output width rebuilds
    assert!(draw_packed(
        pic(&src6, 6, 1, 12),
        &mut dst,
        4,
        1,
        16,
        false,
        &mut xs
    ));
    assert_eq!(xs[..3], [1, 6, 4]);
    assert_eq!(xs.len(), 3 + 3 * 2);
}

#[test]
fn draw_frame_draws_each_pair_its_way_and_refuses_uyvy_on_xrgb() {
    let mut maps = ColumnMaps::default();
    let uy = uyvy(4, 1, 8);
    let rgb: Vec<u8> = (0..16).map(|i| i as u8 * 9).collect();
    // UYVY on UYVY / YUYV = draw_packed
    for (out, swap) in [(OutFormat::Uyvy, false), (OutFormat::Yuyv, true)] {
        let (mut a, mut b) = (vec![0u8; 8], vec![0u8; 8]);
        assert!(draw_frame(
            FOURCC_UYVY,
            pic(&uy, 4, 1, 8),
            out,
            &mut a,
            4,
            1,
            8,
            &mut maps
        ));
        assert!(draw_packed(
            pic(&uy, 4, 1, 8),
            &mut b,
            4,
            1,
            8,
            swap,
            &mut Vec::new()
        ));
        assert_eq!(a, b, "{out:?}");
        for fourcc in [FOURCC_BGRX, FOURCC_BGRA] {
            let (mut a, mut b) = (vec![0u8; 8], vec![0u8; 8]);
            assert!(draw_frame(
                fourcc,
                pic(&rgb, 4, 1, 16),
                out,
                &mut a,
                4,
                1,
                8,
                &mut maps
            ));
            assert!(draw_rgb_as_yuv(
                pic(&rgb, 4, 1, 16),
                &mut b,
                4,
                1,
                8,
                swap,
                &mut Vec::new()
            ));
            assert_eq!(a, b, "{out:?}");
        }
    }
    for fourcc in [FOURCC_BGRX, FOURCC_BGRA] {
        let mut a = vec![0u8; 16];
        assert!(draw_frame(
            fourcc,
            pic(&rgb, 4, 1, 16),
            OutFormat::Xrgb8888,
            &mut a,
            4,
            1,
            16,
            &mut maps
        ));
        assert_eq!(a, rgb);
    }
    let mut a = vec![5u8; 16];
    assert!(!draw_frame(
        FOURCC_UYVY,
        pic(&uy, 4, 1, 8),
        OutFormat::Xrgb8888,
        &mut a,
        4,
        1,
        16,
        &mut maps
    ));
    assert!(!draw_frame(
        u32::from_le_bytes(*b"NV12"),
        pic(&uy, 4, 1, 8),
        OutFormat::Uyvy,
        &mut a,
        4,
        1,
        8,
        &mut maps
    ));
    assert_eq!(a, [5; 16]);
}

#[test]
fn a_change_of_height_or_width_alone_scales() {
    let mut xs = Vec::new();
    // packed: 4 x 1 to 4 x 2 (the same width) repeats the row
    let src = uyvy(4, 1, 8);
    let mut dst = vec![0u8; 16];
    assert!(draw_packed(
        pic(&src, 4, 1, 8),
        &mut dst,
        4,
        2,
        8,
        false,
        &mut xs
    ));
    assert_eq!(dst[..8], src[..8]);
    assert_eq!(dst[8..], src[..8]);
    // rgb: 2 x 1 to 2 x 2 repeats the row; 2 x 2 (padded stride) at the same size keeps both
    let red = [0, 0, 255, 0];
    let blue = [255, 0, 0, 0];
    let (u, v) = chroma709(&red, &blue);
    let row = [u, luma709(&red), v, luma709(&blue)];
    let one = [red, blue].concat();
    let mut dst = vec![0u8; 8];
    assert!(draw_rgb_as_yuv(
        pic(&one, 2, 1, 8),
        &mut dst,
        2,
        2,
        4,
        false,
        &mut xs
    ));
    assert_eq!(dst, [row, row].concat());
    assert_eq!(
        xs.len(),
        3 + 2,
        "the key and one source column per output pixel"
    );
    let two = [
        &red[..],
        &blue[..],
        &[0xEE; 4],
        &blue[..],
        &red[..],
        &[0xEE; 4],
    ]
    .concat();
    let mut dst = vec![0u8; 12];
    assert!(draw_rgb_as_yuv(
        pic(&two, 2, 2, 12),
        &mut dst,
        2,
        2,
        6,
        true,
        &mut xs
    ));
    let (u2, v2) = chroma709(&blue, &red);
    assert_eq!(dst[..4], [luma709(&red), u, luma709(&blue), v]);
    assert_eq!(dst[4..6], [0, 0], "pitch padding untouched");
    assert_eq!(dst[6..10], [luma709(&blue), u2, luma709(&red), v2]);
}

/// The pair's chroma is the ROUNDED average (half up): blue and red 1 and 2 average to 2, which
/// tips U and V over to 129; a truncated average (1) leaves both at 128.
#[test]
fn the_pairs_chroma_averages_rounding_half_up() {
    assert_eq!(chroma709(&[1, 0, 2, 0], &[2, 0, 1, 0]), (129, 129));
    assert_eq!(chroma709(&[1, 0, 1, 0], &[1, 0, 1, 0]), (128, 128));
}

/// The same size, wider than one pair: every pair of every row is converted, the pitch's
/// padding left alone (the row slice is the width's 2 bytes per pixel, not more or less).
#[test]
fn an_unscaled_rgb_frame_converts_every_pair_of_a_row() {
    let (red, blue) = ([0u8, 0, 255, 0], [255u8, 0, 0, 0]);
    let src = [red, blue, blue, red].concat();
    let mut dst = vec![0xAAu8; 10];
    let mut xs = Vec::new();
    assert!(draw_rgb_as_yuv(
        pic(&src, 4, 1, 16),
        &mut dst,
        4,
        1,
        10,
        false,
        &mut xs
    ));
    let (u1, v1) = chroma709(&red, &blue);
    let (u2, v2) = chroma709(&blue, &red);
    assert_eq!(
        dst,
        [
            u1,
            luma709(&red),
            v1,
            luma709(&blue),
            u2,
            luma709(&blue),
            v2,
            luma709(&red),
            0xAA,
            0xAA
        ]
    );
    assert!(xs.is_empty(), "no column map at the same size");
}

/// Scaled, the output row comes from the source row it lands on: 2 rows to 4 gives each twice.
#[test]
fn a_scaled_rgb_frame_takes_each_output_row_from_its_source_row() {
    let (red, blue) = ([0u8, 0, 255, 0], [255u8, 0, 0, 0]);
    let src = [red, blue, blue, red].concat();
    let mut dst = vec![0u8; 16];
    let mut xs = Vec::new();
    assert!(draw_rgb_as_yuv(
        pic(&src, 2, 2, 8),
        &mut dst,
        2,
        4,
        4,
        false,
        &mut xs
    ));
    let (u1, v1) = chroma709(&red, &blue);
    let (u2, v2) = chroma709(&blue, &red);
    let first = [u1, luma709(&red), v1, luma709(&blue)];
    let second = [u2, luma709(&blue), v2, luma709(&red)];
    assert_eq!(dst, [first, first, second, second].concat());
}

/// vstack#51 draw on arrival: a frame drawn strip by strip (the paced copy) is the frame drawn
/// at once, byte for byte, for every source/output pair, at the same size and scaled; a strip
/// touches only its own rows.
#[test]
fn a_frame_drawn_in_strips_is_the_frame_drawn_at_once() {
    let cases: [(u32, OutFormat, usize); 4] = [
        (FOURCC_BGRX, OutFormat::Xrgb8888, 4),
        (FOURCC_UYVY, OutFormat::Uyvy, 2),
        (FOURCC_UYVY, OutFormat::Yuyv, 2),
        (FOURCC_BGRA, OutFormat::Uyvy, 4),
    ];
    for (fourcc, out, src_bpp) in cases {
        for (sw, sh) in [(16usize, 9usize), (10, 7)] {
            let (w, h) = (16usize, 9usize);
            let stride = sw * src_bpp + 8;
            let data: Vec<u8> = (0..stride * sh).map(|i| (i * 7 + 3) as u8).collect();
            let src = pic(&data, sw, sh, stride);
            let pitch = w * out.bpp() as usize / 8 + 4;
            let mut whole = vec![0u8; pitch * h];
            let mut maps = ColumnMaps::default();
            assert!(draw_frame(
                fourcc, src, out, &mut whole, w, h, pitch, &mut maps
            ));
            let mut striped = vec![0u8; pitch * h];
            let mut maps = ColumnMaps::default();
            for rows in [0..2, 2..5, 5..9] {
                let mut before = striped.clone();
                assert!(draw_frame_rows(
                    fourcc,
                    src,
                    out,
                    &mut striped,
                    w,
                    h,
                    pitch,
                    &mut maps,
                    rows.clone()
                ));
                // only this strip's rows changed
                before[rows.start * pitch..rows.end * pitch]
                    .copy_from_slice(&striped[rows.start * pitch..rows.end * pitch]);
                assert_eq!(before, striped, "{fourcc:#x} {out:?} {sw}x{sh} {rows:?}");
            }
            assert_eq!(whole, striped, "{fourcc:#x} {out:?} {sw}x{sh}");
        }
    }
}

#[test]
fn rows_past_the_height_draw_nothing_more() {
    let (w, h) = (4usize, 3usize);
    let data = vec![0x55u8; w * 4 * h];
    let src = pic(&data, w, h, w * 4);
    let mut dst = vec![0u8; w * 4 * h + 16];
    let mut maps = ColumnMaps::default();
    assert!(draw_frame_rows(
        FOURCC_BGRX,
        src,
        OutFormat::Xrgb8888,
        &mut dst,
        w,
        h,
        w * 4,
        &mut maps,
        2..10
    ));
    assert!(dst[..2 * w * 4].iter().all(|b| *b == 0));
    assert!(dst[2 * w * 4..3 * w * 4].iter().all(|b| *b == 0x55));
    assert!(dst[3 * w * 4..].iter().all(|b| *b == 0));
    // an empty range draws nothing yet still answers whether the frame is drawable
    let mut dst2 = vec![0u8; w * 4 * h];
    assert!(draw_frame_rows(
        FOURCC_BGRX,
        src,
        OutFormat::Xrgb8888,
        &mut dst2,
        w,
        h,
        w * 4,
        &mut maps,
        5..9
    ));
    assert!(dst2.iter().all(|b| *b == 0));
    assert!(!draw_frame_rows(
        FOURCC_BGRX,
        pic(&data[..4], w, h, w * 4),
        OutFormat::Xrgb8888,
        &mut dst2,
        w,
        h,
        w * 4,
        &mut maps,
        0..1
    ));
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

/// vstack#51: the whole-frame [`draw_packed`] and the strip [`draw_packed_rows`] (no kept
/// scratch row) draw what [`draw_frame_rows`] does.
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
        let mut rows = vec![0u8; w * 2 * h];
        assert!(draw_packed_rows(
            src,
            &mut rows,
            w,
            h,
            w * 2,
            true,
            &mut Vec::new(),
            0..h
        ));
        assert_eq!(rows, want, "{sw}x{sh}");
    }
}
